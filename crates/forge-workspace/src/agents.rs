//! The agent definitions forge ships, installed into
//! `<config_dir>/agents/`.
//!
//! **The embedded asset is the source of truth**, the same discipline the
//! shipped skills follow (hard rule 28): the installed copy is compared byte
//! for byte and rewritten only when it differs, and the install test fails
//! when an installed copy is not the asset's exact bytes. The directory is
//! the person's as well as forge's, so only a name this table ships or
//! retires, and a temp file the installer itself left behind, is ever
//! removed.

use std::path::{Path, PathBuf};

use crate::handoff::{
    InstallOutcome, compare_file_set, install_outcome, sweep_candidates, write_file_set,
};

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
];

/// Files a previous release installed that this one no longer ships.
const RETIRED: &[&str] = &[];

/// The agents forge installs at boot.
pub fn shipped_agents() -> &'static [ShippedAgent] {
    AGENTS
}

/// The directory every shipped agent installs into:
/// `<config_dir>/agents/`.
pub fn agents_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("agents")
}

/// The file one agent installs as: `<config_dir>/agents/<name>.md`.
pub fn agent_path(config_dir: &Path, name: &str) -> PathBuf {
    agents_dir(config_dir).join(format!("{name}.md"))
}

/// Install every shipped agent into [`agents_dir`].
pub fn install_agents(config_dir: &Path) -> std::io::Result<InstallOutcome> {
    let files: Vec<(&str, &str)> =
        AGENTS.iter().map(|agent| (agent.file, agent.contents)).collect();
    install_agent_files(config_dir, &files, RETIRED)
}

/// Install one set of agent files with an explicit retired list, so the
/// retirement and sweep rules are testable without a release that retires
/// anything.
///
/// Every file is compared byte for byte and only what differs is rewritten,
/// staged as temp files first, so a failed write never lands a half-updated
/// set. Only a temp file this installer left behind or a name it retires is
/// removed; anything else in the directory is the person's own agent and is
/// left alone.
pub(crate) fn install_agent_files(
    config_dir: &Path,
    files: &[(&str, &str)],
    retired: &[&str],
) -> std::io::Result<InstallOutcome> {
    let dir = agents_dir(config_dir);
    // **A symlinked agents directory is refused, not followed.** Writing
    // through it would put forge's definitions wherever the link points, and
    // the sweep would read outside the config dir.
    if let Ok(metadata) = std::fs::symlink_metadata(&dir)
        && metadata.file_type().is_symlink()
    {
        tracing::warn!(
            target: "forge_workspace::agents",
            event_name = "agent_dir_is_a_symlink",
            path = %dir.display(),
            "the agents directory is a symlink; nothing is installed through it",
        );
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{}: the agents directory is a symlink", dir.display()),
        ));
    }
    let (held_a_copy, differing) = compare_file_set(&dir, files)?;
    let sweep = sweep_candidates(&dir, files, retired);
    let Some(outcome) = install_outcome(held_a_copy, &differing, &sweep) else {
        return Ok(InstallOutcome::Unchanged);
    };
    write_file_set(&dir, &differing)?;
    // **A removal that fails is not an install that failed.** The new bytes
    // are already on disk; the leftover is retried on the next boot, and a
    // WARN says so without sending the boot down its failure line.
    let mut removed = 0_usize;
    for path in &sweep {
        match std::fs::remove_file(path) {
            Ok(()) => {
                removed += 1;
                tracing::debug!(
                    target: "forge_workspace::agents",
                    event_name = "agent_file_removed",
                    path = %path.display(),
                    "an agent file was removed",
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                target: "forge_workspace::agents",
                event_name = "agent_file_remove_failed",
                path = %path.display(),
                %error,
                "an agent file could not be removed; the install itself is unaffected",
            ),
        }
    }
    if removed > 0 {
        tracing::info!(
            target: "forge_workspace::agents",
            event_name = "agent_files_swept",
            removed,
            "agent files were removed",
        );
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The catalogue this release ships. A change here is a decision about
    /// the portfolio, not a typo fix.
    const EXPECTED: [&str; 30] = [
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
        "forge-incident-diagnoser",
        "forge-makefile-reviewer",
        "forge-math-reviewer",
        "forge-performance-reviewer",
        "forge-readiness-reviewer",
        "forge-release-auditor",
        "forge-requirements-writer",
        "forge-review-judge",
        "forge-rust-api-reviewer",
        "forge-rust-concurrency-reviewer",
        "forge-rust-soundness-reviewer",
        "forge-safety-critical-reviewer",
        "forge-security-reviewer",
        "forge-shell-reviewer",
        "forge-source-researcher",
        "forge-sre-reviewer",
        "forge-system-designer",
        "forge-test-reviewer",
        "forge-ts-logic-reviewer",
        "forge-ts-ui-reviewer",
    ];

    /// Every test starts from the real catalogue: an empty or truncated
    /// table must fail the checks below rather than pass them vacuously.
    fn agents() -> &'static [ShippedAgent] {
        let agents = shipped_agents();
        assert_eq!(agents.len(), EXPECTED.len(), "the shipped catalogue is not the 30-agent set");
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
    fn the_catalogue_ships_the_thirty_agent_types() {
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
    fn reviewer_agents_are_read_only() {
        for agent in agents().iter().filter(|agent| agent.name != "forge-frontend-builder") {
            let declared = tools(agent);
            assert!(!declared.contains(&"Write"), "{} is read-only", agent.name);
            assert!(!declared.contains(&"Edit"), "{} is read-only", agent.name);
        }
        let builder = tools(agent("forge-frontend-builder"));
        assert!(builder.contains(&"Write") && builder.contains(&"Edit"), "the builder writes");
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
    /// to discard on a formality it was never given. The six agents the
    /// loop does not dispatch as per-change lenses are excluded: the
    /// builder, the authors, and the two standalone dispatches.
    #[test]
    fn every_reviewer_asset_asks_for_its_provenance() {
        const NOT_PER_CHANGE_REVIEWERS: [&str; 6] = [
            "forge-frontend-builder",
            "forge-incident-diagnoser",
            "forge-release-auditor",
            "forge-requirements-writer",
            "forge-source-researcher",
            "forge-system-designer",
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

    #[test]
    fn install_writes_every_asset_byte_identically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outcome = install_agents(dir.path()).expect("install");
        assert_eq!(outcome, crate::handoff::InstallOutcome::Created);
        for agent in agents() {
            let installed = std::fs::read(agent_path(dir.path(), agent.name))
                .unwrap_or_else(|error| panic!("{} did not install: {error}", agent.name));
            assert_eq!(
                installed,
                agent.contents.as_bytes(),
                "{} is its asset's exact bytes",
                agent.name
            );
        }
    }

    #[test]
    fn a_second_install_is_unchanged_and_touches_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        install_agents(dir.path()).expect("install");
        let before =
            std::fs::metadata(agent_path(dir.path(), "forge-code-reviewer")).expect("metadata");
        let outcome = install_agents(dir.path()).expect("second install");
        assert_eq!(outcome, crate::handoff::InstallOutcome::Unchanged);
        let after =
            std::fs::metadata(agent_path(dir.path(), "forge-code-reviewer")).expect("metadata");
        assert_eq!(
            before.modified().ok(),
            after.modified().ok(),
            "an unchanged install writes nothing"
        );
    }

    #[test]
    fn an_edited_agent_file_is_replaced_and_only_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        install_agents(dir.path()).expect("install");
        std::fs::write(agent_path(dir.path(), "forge-shell-reviewer"), "edited").expect("edit");
        let outcome = install_agents(dir.path()).expect("reinstall");
        assert_eq!(outcome, crate::handoff::InstallOutcome::Replaced);
        assert_eq!(
            std::fs::read(agent_path(dir.path(), "forge-shell-reviewer")).expect("read"),
            agent("forge-shell-reviewer").contents.as_bytes(),
        );
    }

    #[test]
    fn a_user_agent_file_in_the_dir_is_never_touched() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(agents_dir(dir.path())).expect("agents dir");
        let mine = agents_dir(dir.path()).join("my-own-agent.md");
        std::fs::write(&mine, "my own definition").expect("write");
        install_agents(dir.path()).expect("install");
        install_agents(dir.path()).expect("reinstall");
        assert_eq!(std::fs::read_to_string(&mine).expect("read"), "my own definition");
    }

    #[test]
    fn a_retired_agent_file_is_removed_and_nothing_else_is() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(agents_dir(dir.path())).expect("agents dir");
        std::fs::write(agents_dir(dir.path()).join("forge-retired.md"), "old").expect("write");
        std::fs::write(agents_dir(dir.path()).join("my-own-agent.md"), "mine").expect("write");
        let files = [("forge-current.md", "current")];
        let outcome =
            install_agent_files(dir.path(), &files, &["forge-retired.md"]).expect("install");
        assert_eq!(outcome, crate::handoff::InstallOutcome::Created);
        assert!(
            !agents_dir(dir.path()).join("forge-retired.md").exists(),
            "the retired file is gone"
        );
        assert!(agents_dir(dir.path()).join("my-own-agent.md").exists(), "the person's file stays");
    }

    #[test]
    fn a_leftover_temp_file_is_swept_without_claiming_a_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        install_agents(dir.path()).expect("install");
        let temp = agents_dir(dir.path()).join("forge-code-reviewer.md.tmp");
        std::fs::write(&temp, "half a write").expect("leftover");
        let outcome = install_agents(dir.path()).expect("install");
        assert_eq!(outcome, crate::handoff::InstallOutcome::Swept);
        assert!(!temp.exists(), "the leftover is removed");
    }

    #[test]
    fn a_symlinked_agents_dir_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        std::os::unix::fs::symlink(outside.path(), agents_dir(dir.path())).expect("symlink");
        let error = install_agents(dir.path()).expect_err("a symlinked dir is refused");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(
            !outside.path().join("forge-code-reviewer.md").exists(),
            "nothing is written through it"
        );
    }
}
