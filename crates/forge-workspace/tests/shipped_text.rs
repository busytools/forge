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

/// The forge SDK worker's source, read for its prompt-template literals only.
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

/// A `const NAME: &str` string literal, sliced from its declaration to the
/// closing `";`. The whole file is not scanned: base code comments
/// legitimately name the worktree path layout.
fn const_string_literal<'a>(source: &'a str, name: &str) -> &'a str {
    let declaration = format!("const {name}");
    let start = source
        .find(&declaration)
        .unwrap_or_else(|| panic!("the {name} const is in forge_sdk_worker.rs"));
    let rest = &source[start..];
    let assign = rest.find("= \"").unwrap_or_else(|| panic!("{name} carries a literal")) + 3;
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
    panic!("the {name} literal closes on ;");
}

#[tokio::test]
async fn shipped_text_never_spells_the_storage_path() {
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
            assert!(
                spec.schema.pointer("/properties/path").is_some(),
                "the documents tool schema was read: {}",
                spec.name,
            );
            sources.push((
                format!("documents tool {} (review {review_available})", spec.name),
                spec.description,
            ));
            sources.push((
                format!("documents tool {} schema (review {review_available})", spec.name),
                serde_json::to_string(&spec.schema).expect("the schema serialises"),
            ));
        }
    }

    let tools = DocumentTools::new(
        MockDocumentFacade::new().into_arc(),
        SessionSlot::orchestrator("TestOrg", "shipped-text"),
        true,
    );
    let refused =
        forge_mcp::ToolProvider::call(&tools, "documents__hand_off", serde_json::json!({}))
            .await
            .expect("the documents provider owns its tool")
            .expect("a call without a path answers a tool error");
    assert!(refused.is_error, "a call without a path is refused");
    let usage = refused
        .blocks
        .iter()
        .map(|block| match block {
            forge_mcp::ToolOutputBlock::Text { text } => text.as_str(),
            forge_mcp::ToolOutputBlock::Image { .. } => panic!("a usage error is text"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        usage.contains("documents__hand_off needs `path`"),
        "the documents usage error was read: {usage}",
    );
    sources.push(("documents tool usage error".to_owned(), usage));

    let browser_hand_off = forge_browser::tools::specs::specs()
        .into_iter()
        .find(|spec| spec.name == "browser_hand_off")
        .expect("browser_hand_off is on the browser surface");
    sources.push((
        "browser tool browser_hand_off".to_owned(),
        browser_hand_off.description.to_owned(),
    ));

    let conduct =
        const_string_literal(FORGE_SDK_WORKER_SOURCE, "FORGE_SESSION_CONDUCT_SYSTEM_PROMPT");
    assert!(
        conduct.contains("A work cut - one feature, one issue, one fix - lands whole"),
        "the conduct literal slice is the real block: {} chars",
        conduct.len(),
    );
    sources.push(("FORGE_SESSION_CONDUCT_SYSTEM_PROMPT".to_owned(), conduct.to_owned()));

    let documents_template =
        const_string_literal(FORGE_SDK_WORKER_SOURCE, "DOCUMENTS_DIRECTORY_PROMPT");
    assert!(
        documents_template.contains("{root}"),
        "the documents directory template keeps its placeholder: {documents_template}",
    );
    sources.push(("DOCUMENTS_DIRECTORY_PROMPT".to_owned(), documents_template.to_owned()));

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

/// The documents-directory prompt template carries a placeholder and no
/// literal config path; only the launch-time stamp supplies the directory.
#[test]
fn the_documents_directory_template_carries_no_literal_config_path() {
    let template = const_string_literal(FORGE_SDK_WORKER_SOURCE, "DOCUMENTS_DIRECTORY_PROMPT");
    assert!(template.contains("{root}"), "the template keeps the placeholder: {template}");
    assert!(
        storage_path_spellings(template).is_empty(),
        "the template spells no storage path: {:?}",
        storage_path_spellings(template),
    );
    assert!(
        !template.contains("projects/") && !template.contains("/tmp/"),
        "the template carries no literal filesystem path: {template}",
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
