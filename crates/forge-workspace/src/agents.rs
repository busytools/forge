//! The installer for the agent definitions forge ships.
//!
//! **The embedded asset is the source of truth**, the same discipline the
//! shipped skills follow (hard rule 28): the installed copy is compared byte
//! for byte and rewritten only when it differs, and the install test fails
//! when an installed copy is not the asset's exact bytes. The definitions and
//! their catalogue live in `forge-skills`. The directory is the person's as
//! well as forge's, so only a name the catalogue ships or retires, and a temp
//! file the installer itself left behind, is ever removed.

use std::path::{Path, PathBuf};

use forge_skills::shipped_agents;

use crate::handoff::{
    InstallOutcome, compare_file_set, install_outcome, is_safe_single_component, skill_file_path,
    sweep_candidates, write_file_set,
};

/// Files a previous release installed that this one no longer ships.
const RETIRED: &[&str] = &[];

/// The directory every shipped agent installs into:
/// `<config_dir>/agents/`.
pub fn agents_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("agents")
}

/// The file one agent installs as: `<config_dir>/agents/<name>.md`.
pub fn agent_path(config_dir: &Path, name: &str) -> PathBuf {
    agents_dir(config_dir).join(format!("{name}.md"))
}

/// Refuse an agent file name that is not one safe single path component under
/// `dir`: the single-component rule runs first, enforcing flatness in the
/// agents directory so the refusal names the agent file. The shared path
/// checker then runs for its remaining checks, refusing an absolute, empty,
/// `.`, `..` or leading-dot component; on its own it would accept a nested
/// name like `sub/nested.md`.
fn check_agent_file_name(dir: &Path, name: &str) -> std::io::Result<()> {
    if !is_safe_single_component(name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unsafe agent file name {name:?}"),
        ));
    }
    skill_file_path(dir, name)?;
    Ok(())
}

/// Install every shipped agent into [`agents_dir`].
pub fn install_agents(config_dir: &Path) -> std::io::Result<InstallOutcome> {
    let agents = shipped_agents();
    for agent in agents {
        if !is_safe_single_component(agent.name) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unsafe agent name {:?}", agent.name),
            ));
        }
    }
    let files: Vec<(&str, &str)> =
        agents.iter().map(|agent| (agent.file, agent.contents)).collect();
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
    // **A bad file or retired name fails the install loudly, before anything
    // is compared or swept.** The sweep skips unsafe names as defence in
    // depth, but a shipped table carrying one is a mistake in the asset and
    // is refused with `InvalidInput` instead of being silently dropped.
    for (name, _) in files {
        check_agent_file_name(&dir, name)?;
    }
    for name in retired {
        check_agent_file_name(&dir, name)?;
    }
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
    use forge_skills::ShippedAgent;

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

    /// **An unsafe retired name fails the install loudly**, before anything
    /// is written, rather than being skipped by the sweep.
    #[test]
    fn an_unsafe_retired_name_is_rejected_before_anything_is_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let files = [("forge-current.md", "current")];
        let error = install_agent_files(dir.path(), &files, &["../escape.md"])
            .expect_err("an unsafe retired name is refused");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        assert!(!agents_dir(dir.path()).exists(), "nothing is created for a refused name");
    }

    /// **An agent file name must be one safe single path component.** A
    /// nested, dot, hidden or empty name is refused before anything is
    /// compared or written, for both the shipped files and the retired list.
    #[test]
    fn an_unsafe_agent_file_name_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        for bad in ["../escape.md", "sub/nested.md", ".hidden.md", "..", "", "/abs.md"] {
            let error = install_agent_files(dir.path(), &[(bad, "contents")], &[])
                .expect_err("an unsafe file name is refused");
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::InvalidInput,
                "{bad:?} is an invalid input: {error}",
            );
            let error =
                install_agent_files(dir.path(), &[("forge-current.md", "contents")], &[bad])
                    .expect_err("an unsafe retired name is refused");
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::InvalidInput,
                "{bad:?} is an invalid input: {error}",
            );
        }
        assert!(!agents_dir(dir.path()).exists(), "nothing is created for a refused name");
    }

    /// **A bad agent file name is named as an agent file.** The refusal comes
    /// from the agent-file rule, and the shared path checker also runs behind
    /// it, so the error a caller reads says which installer refused the name
    /// rather than reading as a shipped skill file path.
    #[test]
    fn an_unsafe_agent_file_name_error_names_an_agent_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        for bad in ["../escape.md", "sub/nested.md", ".hidden.md", "..", "", "/abs.md"] {
            let error = install_agent_files(dir.path(), &[(bad, "contents")], &[])
                .expect_err("an unsafe file name is refused");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{bad:?}: {error}");
            let message = error.to_string();
            assert!(
                message.contains("unsafe agent file name") && !message.contains("shipped"),
                "{bad:?} in the files list: {message}",
            );
            let error =
                install_agent_files(dir.path(), &[("forge-current.md", "contents")], &[bad])
                    .expect_err("an unsafe retired name is refused");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{bad:?}: {error}");
            let message = error.to_string();
            assert!(
                message.contains("unsafe agent file name") && !message.contains("shipped"),
                "{bad:?} in the retired list: {message}",
            );
        }
        assert!(!agents_dir(dir.path()).exists(), "nothing is created for a refused name");
    }
}
