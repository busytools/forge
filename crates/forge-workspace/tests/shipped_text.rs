//! Shipped text names documents by their semantic place, never the config-dir
//! storage path. The resolved directory reaches a session through the
//! prompt's runtime stamp, so no skill, agent, charter, tool description or
//! conduct block spells where it lives on disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use forge_primitives::SessionSlot;
use forge_tools::documents::{DocumentTools, facade::MockDocumentFacade};

/// The storage-path spellings no shipped text may carry.
const FORBIDDEN_STORAGE_PATHS: &[&str] =
    &["~/.claude", ".claude/projects", "projects/<", "memory/documents"];

/// The forge SDK worker's source, read for the conduct-block literal only.
const FORGE_SDK_WORKER_SOURCE: &str = include_str!("../../forge-agent/src/forge_sdk_worker.rs");

/// Every occurrence of a forbidden storage-path spelling in `text`.
fn storage_path_spellings(text: &str) -> Vec<(&'static str, usize)> {
    let mut hits = Vec::new();
    for pattern in FORBIDDEN_STORAGE_PATHS {
        let mut from = 0;
        while let Some(at) = text[from..].find(pattern) {
            hits.push((*pattern, from + at));
            from += at + pattern.len();
        }
    }
    hits
}

/// The `FORGE_SESSION_CONDUCT_SYSTEM_PROMPT` string literal, sliced from its
/// `const` declaration to the closing `";`. The whole file is not scanned:
/// base code comments legitimately name the worktree path layout.
fn conduct_block_literal(source: &str) -> &str {
    let start = source
        .find("const FORGE_SESSION_CONDUCT_SYSTEM_PROMPT")
        .expect("the conduct const is in forge_sdk_worker.rs");
    let rest = &source[start..];
    let assign = rest.find("= \"").expect("the conduct const carries a literal") + 3;
    let body = &rest[assign..];
    let mut escaped = false;
    for (index, ch) in body.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && body.as_bytes().get(index + 1) == Some(&b';') {
            return &body[..index];
        }
    }
    panic!("the conduct literal closes on ;");
}

#[test]
fn shipped_text_never_spells_the_storage_path() {
    let mut sources: Vec<(String, String)> = Vec::new();

    for skill in forge_skills::shipped_skills() {
        for (path, body) in skill.files {
            sources.push((format!("skill {}/{}", skill.name, path), (*body).to_owned()));
        }
    }
    assert!(
        sources.len() > 50,
        "the skill table was read in full, not an empty set: {}",
        sources.len(),
    );

    for agent in forge_skills::shipped_agents() {
        sources.push((format!("agent {}", agent.name), agent.contents.to_owned()));
    }
    assert!(!forge_skills::shipped_agents().is_empty(), "the agent table was read");

    sources.push((
        "orchestrator charter".to_owned(),
        forge_skills::DEFAULT_ORCHESTRATOR_CHARTER.to_owned(),
    ));
    sources.push(("handoff skill".to_owned(), forge_skills::HANDOFF_SKILL.to_owned()));

    for review_available in [true, false] {
        let tools = DocumentTools::new(
            MockDocumentFacade::new().into_arc(),
            SessionSlot::orchestrator("TestOrg", "shipped-text"),
            review_available,
        );
        for spec in forge_mcp::ToolProvider::tools(&tools) {
            assert!(
                spec.description.contains("Hand the reader a document"),
                "the documents tool description was read, not an empty string: {}",
                spec.name,
            );
            sources.push((
                format!("documents tool {} (review {review_available})", spec.name),
                spec.description,
            ));
        }
    }

    let browser_hand_off = forge_browser::tools::specs::specs()
        .into_iter()
        .find(|spec| spec.name == "browser_hand_off")
        .expect("browser_hand_off is on the browser surface");
    sources.push((
        "browser tool browser_hand_off".to_owned(),
        browser_hand_off.description.to_owned(),
    ));

    let conduct = conduct_block_literal(FORGE_SDK_WORKER_SOURCE);
    assert!(
        conduct.contains("A work cut - one feature, one issue, one fix - lands whole"),
        "the conduct literal slice is the real block: {} chars",
        conduct.len(),
    );
    sources.push(("FORGE_SESSION_CONDUCT_SYSTEM_PROMPT".to_owned(), conduct.to_owned()));

    let mut offenders = Vec::new();
    for (label, body) in &sources {
        for (pattern, at) in storage_path_spellings(body) {
            let line = body[..at].matches('\n').count() + 1;
            offenders.push(format!("{label}:{line}: {pattern}"));
        }
    }
    assert!(
        offenders.is_empty(),
        "shipped text must never spell the config-dir storage path:\n{}",
        offenders.join("\n"),
    );
}

#[test]
fn the_storage_path_checker_catches_the_config_dir_spelling() {
    let control = "see ~/.claude/projects/x for the record";
    let hits = storage_path_spellings(control);
    assert!(
        hits.iter().any(|(pattern, _)| *pattern == "~/.claude"),
        "the control's spelling is caught: {hits:?}",
    );
    for (sample, pattern) in [
        ("/cfg/.claude/projects/x", ".claude/projects"),
        ("projects/<key>/documents", "projects/<"),
        ("memory/documents/specs", "memory/documents"),
    ] {
        assert!(
            storage_path_spellings(sample).iter().any(|(hit, _)| *hit == pattern),
            "the checker catches {pattern} in {sample}",
        );
    }
}
