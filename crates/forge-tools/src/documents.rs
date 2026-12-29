//! The document hand-off family: one tool a session calls to hand the person
//! at a client a document - HTML (static, self-contained), SVG, Markdown, PDF
//! or plain text - which opens in the client's own viewer rather than in the
//! conversation.
//!
//! **The tool answers at the reader's decision, like the browser hand-off.**
//! The call parks on the ask and answers when the reader decides:
//! **approve** or **feedback** releases it with the decision, the note and
//! the review the document's filing produced - the viewer's Approve or send
//! feedback, or the dock card's Approve with unsent comments; a review the
//! reader leaves is filed under the document's own scope and named in the
//! answer, so the agent reads it back like any review. **Not now** releases
//! it with the reader's decline.
//! A bare open is not an answer: a reader who opens the document and
//! decides nothing leaves the call parked. A detached client - or no
//! client at all - leaves the call parked, and the ask is re-readable when
//! a client returns; the call is abandoned when the waiting call is dropped
//! (a cancelled turn) or the seat is torn down before an answer.
//!
//! **Any-caller and not toggleable, like the browser**: every session may
//! hand a document out of its session tree, the project's documents
//! directory, or under one of the project's configured `document_roots` -
//! so there is nothing a project could withhold. Every state the read can
//! refuse is the call's failure, with the read's own sentence in it.

use std::sync::Arc;

use forge_primitives::SessionSlot;
use forge_primitives::document::DocumentHandOffEnding;
use forge_primitives::review::doc_scope_ref;
use futures::future::BoxFuture;
use serde_json::Value;

use crate::documents::facade::DocumentFacade;
use crate::native::host::{HostToolBlock, HostToolOutput, HostToolProvider, HostToolSpec};

pub mod facade;

/// One tool's own shape, in the family's terms.
#[async_trait::async_trait]
trait Tool {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn input_schema(&self) -> Value;
    async fn call(&self, input: Value) -> HostToolOutput;
}

/// One tool as the host advertises it.
fn spec(tool: &dyn Tool) -> HostToolSpec {
    HostToolSpec {
        name: tool.name().to_owned(),
        description: tool.description().to_owned(),
        input_schema: tool.input_schema(),
        deferred: true,
    }
}

/// The document family's host-native tools, over one caller's facade.
pub struct DocumentTools {
    hand_off: HandOffTool,
}

impl DocumentTools {
    pub fn new(facade: Arc<dyn DocumentFacade>, slot: SessionSlot) -> Self {
        Self { hand_off: HandOffTool { facade, slot } }
    }
}

impl HostToolProvider for DocumentTools {
    fn tools(&self) -> Vec<HostToolSpec> {
        vec![spec(&self.hand_off)]
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
    ) -> BoxFuture<'a, Option<Result<HostToolOutput, String>>> {
        Box::pin(async move {
            // A name this family does not own is not its call to answer.
            let tool: &dyn Tool = match name {
                "documents__hand_off" => &self.hand_off,
                _ => return None,
            };
            Some(Ok(tool.call(input).await))
        })
    }
}

/// What the model reads about the tool before calling it: what it hands
/// over, when `reviewable` earns its place, and which moment this answers.
const DESCRIPTION: &str = "\
Hand the reader a document from this session's working tree, the project's \
documents directory, or one of the project's document roots, opened in \
their own viewer. This tool is for \
documents - HTML (static, self-contained), SVG, Markdown, PDF and plain text; \
an interactive page - an HTML mockup you drive, a live app or a form - or a \
PNG goes to the browser instead: navigate to it and hand off that tab with \
`browser_hand_off`, never this tool. Use it when a \
document is the thing the reader should see - a plan, a report, a spec - \
rather than part of the conversation; a document the reader is meant to \
review goes here with `reviewable: true`, never as a path or link in \
chat. `path` is relative to the working directory or the project's documents \
directory, or absolute under one of the project's `document_roots` or the \
project's documents directory. Pass `reason`: what the person should do with \
it, in your own words; it is what they read while deciding. An HTML document \
written for a reader uses the shipped `d-*` design vocabulary from the \
forge-document template (a TLDR band, callouts, steps, stat tiles, tables and \
figures): the viewer styles those classes from the one theme, so the document \
looks designed with no author CSS. An HTML or SVG document for review should \
be one self-contained file (inline CSS and SVG, `data:` URIs only) with \
`data-anchor=\"<stable-key>\"` on every section, paragraph, list item, \
figure, table, SVG group or SVG `<text>` a reader may comment on; keep the \
keys stable across revisions. \
Whether the page draws comment targets is the viewer's rule, not this \
flag: Markdown, text, HTML and SVG documents draw comment targets and \
carry comments, whoever opened them, a deep link included, so the flag \
does not gate that; a PDF opens read-only; any other kind, such as `.rs` \
or `.toml`, opens by name only, with no comment targets, and the flag is \
accepted but no review can be filed on one. Set `reviewable: true` to \
ask the reader for a review: the flag only records the request on the \
pending ask, where the reader's card says the session asked for comments, \
and the review the reader files arrives under the document's own scope. \
Passing `reviewable: true` for a PDF is refused at the hand-off, before \
any ask, with \"a PDF opens read-only; it cannot be handed reviewable\". \
**The reader \
answers with one of three endings: approve, send feedback, or not now.** \
Approve lets you proceed; send feedback sends the document back to revise \
and hand off again, and you keep handing it off until the reader approves; \
not now means the reader declined and is not reading it. Approval is the \
one signal to proceed, and approve and send feedback may never be read as \
each other; the one feedback box reaches you with either approve or send \
feedback, though approve may leave it empty and send feedback may not. \
A bare open answers nothing: a reader who opens the document and decides \
nothing leaves the call parked, and **this call waits for them**. The card \
is where the reader decides this call, so never pre-ask the same decision \
in chat first.";

/// The one tool: the hand-off itself.
struct HandOffTool {
    facade: Arc<dyn DocumentFacade>,
    slot: SessionSlot,
}

#[async_trait::async_trait]
impl Tool for HandOffTool {
    fn name(&self) -> &'static str {
        // The family segment is the family: every forge tool is
        // `<family>__<verb>`, and the client reads the card and glyph out of
        // that segment - a tool without one draws as the generic call
        // (the maintainer, the look: "every tool has its own glyph").
        "documents__hand_off"
    }

    fn description(&self) -> &'static str {
        DESCRIPTION
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "The document's path, relative to the working directory or \
                                    the project's documents directory, or absolute under one of \
                                    the project's `document_roots` or the project's documents \
                                    directory.",
                },
                "reviewable": {
                    "type": "boolean",
                    "description": "Ask the reader for a review of this document. Whether the \
                                    page draws comment targets is the viewer's rule, not this \
                                    flag: Markdown, text, HTML and SVG documents draw comment \
                                    targets and carry comments, whoever opened them, a deep \
                                    link included, so the flag does not gate that; a PDF opens \
                                    read-only; any other kind, such as `.rs` or `.toml`, opens \
                                    by name only, with no comment targets, and the flag is \
                                    accepted but no review can be filed on one. The flag only \
                                    records the request on the pending ask, where the reader's \
                                    card says the session asked for comments, and the review \
                                    the reader files arrives under the document's own scope. \
                                    Passing `reviewable: true` for a PDF is refused at the \
                                    hand-off, before any ask, with \"a PDF opens read-only; it \
                                    cannot be handed reviewable\".",
                },
                "reason": {
                    "type": "string",
                    "description": "What the person should do with it, in your own words - shown \
                                    verbatim while they decide.",
                },
            },
            "required": ["path", "reason"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: Value) -> HostToolOutput {
        let started = std::time::Instant::now();
        let outcome = self.hand_off(input).await;
        // The record of calls: what was handed, for whom, and how it ended.
        // `debug` because a hand-off is the session's own work rather than a
        // problem forge has.
        tracing::debug!(
            // The target keeps the name the log stream has always carried;
            // a filter or a saved grep written against it still matches.
            target: "forge_workspace::documents",
            event_name = "document_hand_off",
            slot = %self.slot.display(),
            ok = outcome.is_ok(),
            ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "a document hand-off returned",
        );
        match outcome {
            Ok(text) => HostToolOutput { blocks: vec![HostToolBlock::Text(text)], is_error: false },
            Err(why) => HostToolOutput::error(why),
        }
    }
}

impl HandOffTool {
    async fn hand_off(&self, args: Value) -> Result<String, String> {
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            return Err("documents__hand_off needs `path`: the document's path, relative to this \
                 session's working directory or the project's documents directory, or \
                 absolute under one of the project's document_roots or the project's documents \
                 directory"
                .to_owned());
        };
        let reviewable = match args.get("reviewable") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(flag)) => *flag,
            Some(other) => return Err(format!("`reviewable` is true or false, not {other}")),
        };
        let Some(reason) = args
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned)
        else {
            return Err("documents__hand_off needs `reason`: what the person should do".to_owned());
        };
        let (resolved, ending) =
            self.facade.hand_off(&self.slot, path, reviewable, &reason).await?;
        Ok(match ending {
            DocumentHandOffEnding::Approve { review_id, note } => {
                let opened = format!(
                    "The reader approved {resolved}. Approval is the one signal to proceed."
                );
                format!(
                    "{opened}{}{}",
                    Self::note_line(note.as_deref()),
                    Self::review_line(&resolved, review_id.as_deref())
                )
            }
            DocumentHandOffEnding::Feedback { review_id, note } => {
                let refused = format!(
                    "The reader sent feedback at {resolved}. This is not approval: \
                     revise the document and hand it off again, and keep handing it \
                     off until the reader approves."
                );
                return Err(format!(
                    "{refused}{}{}",
                    Self::note_line(note.as_deref()),
                    Self::review_line(&resolved, review_id.as_deref())
                ));
            }
            DocumentHandOffEnding::NotNow => {
                return Err("the reader said not now, so nothing opened".to_owned());
            }
            DocumentHandOffEnding::Abandoned => {
                return Err("The session went away before the hand-off was answered.".to_owned());
            }
        })
    }

    /// The reader's own words, carried verbatim and said to be theirs.
    fn note_line(note: Option<&str>) -> String {
        match note {
            Some(note) => format!(" Their note: {note}"),
            None => String::new(),
        }
    }

    /// The review the document's filing produced - the viewer's Approve or
    /// send feedback, or the dock card's Approve with unsent comments - named
    /// the id and scope plus the call that reads it back.
    fn review_line(resolved: &str, review_id: Option<&str>) -> String {
        let Some(review_id) = review_id else {
            return String::new();
        };
        let scope = doc_scope_ref(resolved);
        format!(
            " Their comments are filed as the review {review_id} under the document's own \
             scope, {scope} - read them back with review__get and pass that scope."
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use forge_primitives::SessionSlot;
    use serde_json::json;

    use super::*;
    use crate::documents::facade::{DocumentFacade, MockDocumentFacade};

    fn seat() -> SessionSlot {
        SessionSlot::from_str_for_test("caller")
    }

    fn tool(facade: Arc<dyn DocumentFacade>) -> HandOffTool {
        HandOffTool { facade, slot: seat() }
    }

    /// The whole call: the path, the reviewable flag and the reason cross to
    /// the hand-off for the caller's own seat, and the answer carries the
    /// resolved path and the ending the park released on.
    #[tokio::test]
    async fn a_hand_off_carries_the_path_and_the_flag_for_the_callers_seat() {
        let mock = Arc::new(MockDocumentFacade::new());
        *mock.answer.lock() = Ok((
            "/proj/docs/readme.md".to_owned(),
            DocumentHandOffEnding::Approve { review_id: None, note: None },
        ));

        let out = tool(Arc::clone(&mock) as Arc<dyn DocumentFacade>)
            .call(json!({
                "path": "docs/readme.md",
                "reviewable": true,
                "reason": "approve the plan before I cut it",
            }))
            .await;

        assert!(!out.is_error, "{:?}", out.blocks);
        assert_eq!(
            mock.calls.lock().as_slice(),
            [("docs/readme.md".to_owned(), true, "approve the plan before I cut it".to_owned(),)],
            "the path, the flag and the reason cross verbatim",
        );
        assert_eq!(
            mock.seats.lock().as_slice(),
            [seat()],
            "and for the seat that called, so the path cannot resolve against another tree",
        );
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("/proj/docs/readme.md"), "the answer carries the resolved path");
    }

    /// A refused read is the call's failure, with the read's own sentence in
    /// it - the same one a viewer draws.
    #[tokio::test]
    async fn a_refused_read_is_a_tool_error_with_the_reads_reason() {
        let mock = Arc::new(MockDocumentFacade::new());
        *mock.answer.lock() =
            Err("the path resolves outside the session's tree: ../../etc/passwd".to_owned());

        let out = tool(Arc::clone(&mock) as Arc<dyn DocumentFacade>)
            .call(json!({ "path": "../../etc/passwd", "reason": "check the file" }))
            .await;

        assert!(out.is_error, "{:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("outside the session's tree"), "{text}");
    }

    /// A finish that filed a review names the scope it landed under and the
    /// review's own id, so the agent reads it back without a failed call
    /// first; a finish with nothing commented names neither.
    #[tokio::test]
    async fn a_finished_hand_offs_answer_names_the_review_and_its_scope() {
        let mock = Arc::new(MockDocumentFacade::new());
        *mock.answer.lock() = Ok((
            "/proj/docs/readme.md".to_owned(),
            DocumentHandOffEnding::Approve { review_id: Some("r-7".to_owned()), note: None },
        ));
        let tool = tool(Arc::clone(&mock) as Arc<dyn DocumentFacade>);

        let with_review =
            tool.call(json!({ "path": "docs/readme.md", "reason": "read the readme" })).await;
        assert!(!with_review.is_error, "{:?}", with_review.blocks);
        let text = crate::test_support::block_text(&with_review.blocks[0]);
        assert!(text.contains("r-7"), "the answer names the review: {text}");
        assert!(text.contains("doc:/proj/docs/readme.md"), "and the scope: {text}");
        assert!(
            text.contains("read them back with review__get and pass that scope"),
            "and the call that reads them back, for a session that has it: {text}",
        );

        *mock.answer.lock() = Ok((
            "/proj/docs/readme.md".to_owned(),
            DocumentHandOffEnding::Approve { review_id: None, note: None },
        ));
        let without =
            tool.call(json!({ "path": "docs/readme.md", "reason": "read the readme" })).await;
        assert!(!without.is_error, "{:?}", without.blocks);
        let text = crate::test_support::block_text(&without.blocks[0]);
        assert!(!text.contains("doc:"), "nothing commented, so no scope to name: {text}");
    }

    /// **Approve and feedback are different answers, and the note rides
    /// both verbatim.** Approval is the one signal an agent may act on;
    /// feedback says the opposite in its own words and keeps the reader's
    /// note exactly as they wrote it.
    #[tokio::test]
    async fn approve_and_feedback_carry_the_note_and_never_read_as_each_other() {
        let mock = Arc::new(MockDocumentFacade::new());
        let tool = tool(Arc::clone(&mock) as Arc<dyn DocumentFacade>);

        *mock.answer.lock() = Ok((
            "/proj/docs/readme.md".to_owned(),
            DocumentHandOffEnding::Approve {
                review_id: Some("r-7".to_owned()),
                note: Some("ship it".to_owned()),
            },
        ));
        let approved = tool
            .call(json!({
                "path": "docs/readme.md",
                "reviewable": true,
                "reason": "approve the plan before I cut it",
            }))
            .await;
        assert!(!approved.is_error, "an approval is a success: {:?}", approved.blocks);
        let text = crate::test_support::block_text(&approved.blocks[0]);
        assert!(text.contains("approved"), "the answer says what happened: {text}");
        assert!(text.contains("ship it"), "and carries the note verbatim: {text}");
        assert!(text.contains("read them back with review__get"), "and the review: {text}");

        *mock.answer.lock() = Ok((
            "/proj/docs/readme.md".to_owned(),
            DocumentHandOffEnding::Feedback {
                review_id: Some("r-8".to_owned()),
                note: Some("the table is wrong".to_owned()),
            },
        ));
        let refused = tool
            .call(json!({
                "path": "docs/readme.md",
                "reviewable": true,
                "reason": "approve the plan before I cut it",
            }))
            .await;
        assert!(refused.is_error, "feedback is not a hand-off success: {:?}", refused.blocks);
        let text = crate::test_support::block_text(&refused.blocks[0]);
        assert!(text.contains("sent feedback"), "the reader's answer is named: {text}");
        assert!(text.contains("the table is wrong"), "the note reaches the agent: {text}");
        assert!(
            text.contains("revise the document and hand it off again"),
            "and the loop's next step is stated: {text}",
        );
        assert!(
            text.contains("keep handing it off until the reader approves"),
            "and the loop is until approval: {text}",
        );
        assert!(text.contains("not approval"), "never read as done: {text}");
    }

    /// The reader's decline and an abandoned hand-off are the call's
    /// failures, each with its own sentence - the agent must not read either
    /// as done.
    #[tokio::test]
    async fn a_declined_or_abandoned_hand_off_fails_with_its_reason() {
        let mock = Arc::new(MockDocumentFacade::new());
        let tool = tool(Arc::clone(&mock) as Arc<dyn DocumentFacade>);

        *mock.answer.lock() =
            Ok(("/proj/docs/readme.md".to_owned(), DocumentHandOffEnding::NotNow));
        let out = tool.call(json!({ "path": "docs/readme.md", "reason": "read the readme" })).await;
        assert!(out.is_error, "a decline is not a success: {:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("not now"), "{text}");

        *mock.answer.lock() =
            Ok(("/proj/docs/readme.md".to_owned(), DocumentHandOffEnding::Abandoned));
        let out = tool.call(json!({ "path": "docs/readme.md", "reason": "read the readme" })).await;
        assert!(out.is_error, "an abandoned hand-off is not a success: {:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert_eq!(text, "The session went away before the hand-off was answered.", "{text}");
    }

    /// `reviewable` is off unless asked for: everything the agent did not
    /// flag opens read-only.
    #[tokio::test]
    async fn reviewable_is_off_unless_asked_for() {
        let mock = Arc::new(MockDocumentFacade::new());

        let out = tool(Arc::clone(&mock) as Arc<dyn DocumentFacade>)
            .call(json!({ "path": "notes.md", "reason": "check the notes" }))
            .await;

        assert!(!out.is_error, "{:?}", out.blocks);
        assert_eq!(
            mock.calls.lock().as_slice(),
            [("notes.md".to_owned(), false, "check the notes".to_owned())],
            "an absent flag reads as read-only",
        );
    }

    /// No path is the call's own mistake, answered before anything reads.
    #[tokio::test]
    async fn a_hand_off_without_a_path_is_refused() {
        let mock = Arc::new(MockDocumentFacade::new());

        let out = tool(Arc::clone(&mock) as Arc<dyn DocumentFacade>).call(json!({})).await;

        assert!(out.is_error, "{:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("`path`"), "{text}");
        assert!(mock.calls.lock().is_empty(), "and nothing read");
    }

    /// A blank reason is no ask: it would hand a document to a person with
    /// nothing to say what to do with it. Missing and whitespace-only are
    /// both refused, before anything reads.
    #[tokio::test]
    async fn a_hand_off_without_a_reason_is_refused() {
        let mock = Arc::new(MockDocumentFacade::new());
        for input in [
            json!({ "path": "docs/readme.md" }),
            json!({ "path": "docs/readme.md", "reason": "  \t " }),
        ] {
            let out = tool(Arc::clone(&mock) as Arc<dyn DocumentFacade>).call(input.clone()).await;
            assert!(out.is_error, "a blank reason is refused for {input}: {:?}", out.blocks);
            let text = crate::test_support::block_text(&out.blocks[0]);
            assert_eq!(
                text, "documents__hand_off needs `reason`: what the person should do",
                "{text}",
            );
        }
        assert!(mock.calls.lock().is_empty(), "and nothing read");
    }

    /// The schema tells a caller `reason` is required, so a model reading
    /// the tool learns the person reads it before the call.
    #[test]
    fn the_hand_off_schema_requires_a_reason() {
        let tools = DocumentTools::new(MockDocumentFacade::new().into_arc(), seat());
        let spec = HostToolProvider::tools(&tools).into_iter().next().expect("one tool");
        assert_eq!(
            spec.input_schema["properties"]["reason"]["type"], "string",
            "the reason is a string property: {}",
            spec.input_schema,
        );
        assert_eq!(
            spec.input_schema["required"],
            json!(["path", "reason"]),
            "and is listed as required beside path: {}",
            spec.input_schema,
        );
    }

    /// **A PDF is refused for a review at the hand-off itself.** The
    /// description and the schema say `reviewable: true` on a PDF is
    /// refused before any ask, with the read's own sentence.
    #[test]
    fn the_description_and_the_schema_refuse_a_reviewable_pdf() {
        let tokens = [
            "reviewable: true",
            "PDF",
            "refused at the hand-off",
            "before any ask",
            "read-only",
            "cannot be handed reviewable",
        ];
        let tool = tool(MockDocumentFacade::new().into_arc());
        let description = tool.description();
        for token in tokens {
            assert!(description.contains(token), "the refusal is stated: {description}");
        }
        let tools = DocumentTools::new(MockDocumentFacade::new().into_arc(), seat());
        let spec = HostToolProvider::tools(&tools).into_iter().next().expect("one tool");
        let reviewable = spec.input_schema["properties"]["reviewable"]["description"]
            .as_str()
            .expect("the reviewable description is a string");
        for token in tokens {
            assert!(reviewable.contains(token), "the schema states the refusal: {reviewable}");
        }
    }

    /// **`reviewable` is stated once, accurately, on every surface.** Whether
    /// the page draws comment targets is the viewer's rule, not the flag;
    /// Markdown, text, HTML and SVG documents carry comments whoever opened
    /// them; the request's `reviewable: true` only records the ask on the
    /// pending ask, and is accepted with no review possible on a kind that
    /// draws no comment targets, and refused for a PDF.
    #[test]
    fn the_description_and_the_schema_state_what_reviewable_means() {
        let shared = [
            "viewer's rule",
            "not this flag",
            "Markdown, text, HTML and SVG",
            "draw comment targets",
            "carry comments",
            "whoever opened them",
            "deep link",
            "does not gate",
            "read-only",
            "opens by name only",
            "no comment targets",
            "accepted",
            "no review can be filed",
            "pending ask",
            "asked for comments",
            "own scope",
        ];
        let request = ["reviewable: true", "ask the reader for a review"];
        let tool = tool(MockDocumentFacade::new().into_arc());
        let description = tool.description();
        for token in shared {
            assert!(description.contains(token), "the description states it: {description}");
        }
        for token in request {
            assert!(description.contains(token), "the request is the session's ask: {description}");
        }
        let tools = DocumentTools::new(MockDocumentFacade::new().into_arc(), seat());
        let spec = HostToolProvider::tools(&tools).into_iter().next().expect("one tool");
        let reviewable = spec.input_schema["properties"]["reviewable"]["description"]
            .as_str()
            .expect("the reviewable description is a string");
        for token in shared {
            assert!(reviewable.contains(token), "the schema states it: {reviewable}");
        }
    }

    /// **One name for the project's documents directory, on every surface.**
    /// The description and the schema resolve `path` and `document_roots`
    /// against the project's documents directory and none carries a stale
    /// name.
    #[test]
    fn the_description_and_the_schema_name_the_project_documents_directory() {
        let tools = DocumentTools::new(MockDocumentFacade::new().into_arc(), seat());
        let spec = HostToolProvider::tools(&tools).into_iter().next().expect("one tool");
        let path = spec.input_schema["properties"]["path"]["description"]
            .as_str()
            .expect("the path description is a string");
        let description_tool = tool(MockDocumentFacade::new().into_arc());
        let surfaces = [("description", description_tool.description()), ("schema", path)];
        let relative = "relative to the working directory";
        let directory = "the project's documents directory";
        for (surface, text) in surfaces {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let relative_at = text.find(relative).unwrap_or_else(|| {
                panic!("the {surface} states the relative branch: {relative} in {text}")
            });
            let after_relative = relative_at + relative.len();
            let absolute_at = text[after_relative..].find("absolute").map_or_else(
                || {
                    panic!(
                        "the {surface} states the absolute branch after the relative one: {text}"
                    )
                },
                |at| after_relative + at,
            );
            assert!(
                absolute_at > relative_at,
                "the {surface} states the relative branch before the absolute one: {text}",
            );
            let relative_branch = &text[relative_at..absolute_at];
            let absolute_tail = &text[absolute_at..];
            let absolute_end = absolute_tail.find(". ").unwrap_or(absolute_tail.len());
            let absolute_branch = &absolute_tail[..absolute_end];
            assert!(
                relative_branch.contains(directory),
                "the {surface} resolves a relative path under both bases, naming {directory}: \
                 {relative_branch}",
            );
            assert!(
                absolute_branch.contains("document_roots"),
                "the {surface} resolves an absolute path under document_roots: {absolute_branch}",
            );
            assert!(
                absolute_branch.contains(directory),
                "the {surface} resolves an absolute path under {directory}: {absolute_branch}",
            );
            for stale in [
                "that documents directory",
                "derived documents directory",
                "seat's project documents directory",
            ] {
                assert!(!text.contains(stale), "the {surface} uses one name: {stale} in {text}");
            }
        }
    }

    /// **The description states the reason and the design vocabulary
    /// before the call.** The reason is what the person reads while
    /// deciding, and a document written for a reader uses the shipped `d-*`
    /// classes the viewer styles from the one theme.
    #[test]
    fn the_description_states_the_reason_and_the_d_design_vocabulary() {
        let tool = tool(MockDocumentFacade::new().into_arc());
        let description = tool.description();
        for token in [
            "`reason`",
            "what the person should do with it",
            "in your own words",
            "while deciding",
            "`d-*`",
            "design vocabulary",
            "forge-document",
            "TLDR band",
            "callouts",
            "stat tiles",
            "tables",
            "figures",
            "one theme",
            "author CSS",
        ] {
            assert!(description.contains(token), "the description states it: {description}");
        }
    }

    /// The description is read at the moment a caller reaches for the tool,
    /// so the delivery rule lives there too: a document the reader is meant
    /// to review goes through the hand-off, never as a path or link in
    /// chat.
    #[test]
    fn the_description_sends_a_review_document_through_the_hand_off() {
        let tool = tool(MockDocumentFacade::new().into_arc());
        let description = tool.description();
        for token in ["reviewable: true", "never as a path or link in chat"] {
            assert!(
                description.contains(token),
                "the description carries the delivery rule {token:?}: {description}",
            );
        }
    }

    /// **The hand-off's card is where the reader decides.** The call already
    /// waits on the reader's answer, so a chat ask for the same decision is
    /// a second ask for one hand-off.
    #[test]
    fn the_description_says_the_card_is_where_the_reader_decides() {
        let tool = tool(MockDocumentFacade::new().into_arc());
        let description = tool.description();
        for token in [
            "The card is where the reader decides",
            "never pre-ask the same decision in chat first",
        ] {
            assert!(
                description.contains(token),
                "the description must say the card is where the reader decides, with {token:?}: \
                 {description}",
            );
        }
    }

    /// **A static document comes here and an interactive page goes to the
    /// browser.** The description is read before the call: static HTML and SVG
    /// documents go through this hand-off as self-contained files with stable
    /// `data-anchor` keys, while an interactive page or a PNG goes to the
    /// browser's tab hand-off instead. A PDF always opens read-only.
    #[test]
    fn the_description_routes_visual_artifacts_to_the_browser() {
        let tool = tool(MockDocumentFacade::new().into_arc());
        let description = tool.description();
        for token in [
            "HTML (static, self-contained)",
            "SVG, Markdown, PDF and plain text",
            "interactive page",
            "PNG",
            "browser_hand_off",
            "never this tool",
            "self-contained file",
            "inline CSS",
            "data:",
            "data-anchor",
            "on every section, paragraph, list item, figure, table",
            "SVG group or SVG `<text>`",
            "a reader may comment on",
            "read-only",
        ] {
            assert!(
                description.contains(token),
                "the routing rule is stated with {token:?}: {description}",
            );
        }
    }

    /// **The three endings and the loop are stated before the call.** A
    /// session reads the paragraph at the moment it reaches for the tool: the
    /// reader answers by approving, sending feedback or saying not now; what
    /// each ending means; a bare open answers nothing; and the note that
    /// rides approve and feedback. The conduct block pins the same contract
    /// for a session that never opens the tool.
    #[test]
    fn the_description_states_the_hand_offs_loop() {
        let tool = tool(MockDocumentFacade::new().into_arc());
        let description = tool.description();
        for token in [
            "approve",
            "send feedback",
            "not now",
            "proceed",
            "revise",
            "hand off again",
            "approves",
            "signal",
            "declined",
            "not reading it",
            "each other",
            "feedback box",
            "either",
            "empty",
            "may not",
            "bare open",
            "answers nothing",
            "parked",
            "waits for them",
        ] {
            assert!(
                description.contains(token),
                "the hand-off's answer contract is stated: {description}",
            );
        }
    }

    /// The family registers exactly one tool, under the name a prompt calls
    /// it by.
    #[test]
    fn the_family_registers_one_tool_named_documents_hand_off() {
        let tools = DocumentTools::new(MockDocumentFacade::new().into_arc(), seat());
        let names: Vec<String> =
            HostToolProvider::tools(&tools).into_iter().map(|tool| tool.name).collect();
        assert_eq!(names, ["documents__hand_off"]);
    }

    /// Every name the family advertises is one its dispatcher answers, and a
    /// name it does not own is not its call to answer. The specs and the
    /// `call` match are two hand-maintained lists, so a renamed arm must
    /// redden here rather than leave a tool advertised but undispatchable.
    #[tokio::test]
    async fn every_advertised_documents_tool_is_dispatchable() {
        let tools = DocumentTools::new(MockDocumentFacade::new().into_arc(), seat());
        for spec in HostToolProvider::tools(&tools) {
            assert!(
                HostToolProvider::call(&tools, &spec.name, json!({ "path": "notes.md" }))
                    .await
                    .is_some(),
                "{} is advertised but no call arm answers it",
                spec.name,
            );
        }
        assert!(
            HostToolProvider::call(&tools, "documents__not_a_tool", json!({})).await.is_none(),
            "a name this family does not own is not its call to answer",
        );
    }
}
