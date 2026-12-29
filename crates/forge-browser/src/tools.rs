//! The browser family: the core `@playwright/mcp` tools, forwarded to the
//! server's browser fleet.
//!
//! **Names are upstream's, exactly, and so are the argument shapes except
//! the family's own additions and moves** (a hand-off `tab`, a forced click,
//! `expression`, and `browser_tabs`' page-id `tab` in place of upstream's
//! `index`). A prompt written
//! against a Playwright MCP server names `browser_navigate` and passes a
//! snapshot's `target` ref, so the tools register unprefixed, with upstream's
//! argument schemas - transcribed from `@playwright/mcp` 0.0.83's
//! `tools/list`, the capture preserved with the V1 spec. Anything this family
//! added on top (a hand-off `tab`, a forced click) would be a shape upstream
//! does not have and a prompt that means something else here. Five
//! descriptions differ from upstream's: the close's is this family's own,
//! because a close here closes the session's current tab; the snapshot's
//! gains the sentences on a ref's lifetime and on driving a page that keeps
//! changing; `browser_tabs` states the one-tab rule; and
//! `browser_handle_dialog` says which tab it can clear; and `browser_resize`
//! says the window follows an attached viewer and is refused while one is
//! watching or controlling, and while a recording is running.
//!
//! **The family is any-caller, and it is not a toggleable one.** The browser
//! is one machine-global one, not a scope like reviews or crons: every
//! session may drive it, with one exception - `browser_end_host` belongs to a
//! project's orchestrator, because it ends a host every session on the profile
//! shares, and a thread is refused by name. A workspace with no fleet answers
//! the no-host refusal rather than pretending the surface is absent.
//!
//! **The tool carries no logic.** It forwards the call to the fleet and
//! hands back the parts it returned - refs only mean something inside that
//! browser's own page state, so the server drives the page rather than
//! answering for it.

use std::sync::Arc;

use forge_primitives::SessionSlot;
use forge_primitives::browser::{BrowserPart, HandOffEnding};
use forge_tools::native::host::{HostToolBlock, HostToolOutput, HostToolProvider, HostToolSpec};
use futures::future::BoxFuture;
use serde_json::Value;

use crate::tools::facade::BrowserFacade;

pub mod facade;

pub mod specs;

/// The browser family's host-native tools, over one caller's facade.
pub struct BrowserTools {
    tools: Vec<BrowserTool>,
}

impl BrowserTools {
    pub fn new(facade: Arc<dyn BrowserFacade>, slot: SessionSlot) -> Self {
        let mut specs = specs::specs().into_iter().peekable();
        let mut tools = Vec::new();
        while let Some(spec) = specs.next() {
            // The last spec takes the caller's own handles, so nothing is
            // left holding the originals once every tool is registered.
            if specs.peek().is_none() {
                tools.push(BrowserTool { spec, facade, slot });
                break;
            }
            tools.push(BrowserTool { spec, facade: Arc::clone(&facade), slot: slot.clone() });
        }
        Self { tools }
    }
}

impl HostToolProvider for BrowserTools {
    fn tools(&self) -> Vec<HostToolSpec> {
        self.tools.iter().map(|tool| spec(tool)).collect()
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: serde_json::Value,
    ) -> BoxFuture<'a, Option<Result<HostToolOutput, String>>> {
        Box::pin(async move {
            // A name this family does not own is not its call to answer.
            let tool = self.tools.iter().find(|tool| tool.name() == name)?;
            Some(Ok(tool.call(input).await))
        })
    }
}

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

/// One registered tool: upstream's spec, plus the caller it acts for.
struct BrowserTool {
    spec: specs::ToolSpec,
    facade: Arc<dyn BrowserFacade>,
    slot: SessionSlot,
}

#[async_trait::async_trait]
impl Tool for BrowserTool {
    fn name(&self) -> &'static str {
        self.spec.name
    }

    fn description(&self) -> &'static str {
        self.spec.description
    }

    fn input_schema(&self) -> Value {
        self.spec.schema.clone()
    }

    async fn call(&self, input: Value) -> HostToolOutput {
        let started = std::time::Instant::now();
        let outcome = match (self.spec.name, self.slot.is_orchestrator()) {
            // **The end-host door is the orchestrator's**: it takes every session's
            // tabs on the profile, so a thread asks its orchestrator rather than
            // ending a host other sessions are using. The refusal is an
            // outcome like any other, so the record below counts it.
            ("browser_end_host", false) => {
                Err("browser_end_host is the project orchestrator's: it ends the browser host shared by \
                 every session on the profile this project resolves to, including sessions in \
                 other projects. Ask your orchestrator to call it."
                    .to_owned())
            }
            ("browser_hand_off", _) => self.hand_off(input).await,
            _ => self.facade.call(&self.slot, self.spec.name, input).await,
        };
        // The record of calls: what ran, for whom, and how it ended. `debug`
        // because a browser call is the session's own work rather than a
        // problem forge has.
        tracing::debug!(
            target: "forge_workspace::browser",
            event_name = "browser_call",
            tool = self.spec.name,
            slot = %self.slot.display(),
            ok = outcome.is_ok(),
            ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "a browser tool call returned",
        );
        match outcome {
            Ok(parts) => parts_output(parts),
            Err(why) => HostToolOutput::error(why),
        }
    }
}

impl BrowserTool {
    /// **The one tool whose logic is the core's own.** Every other tool
    /// forwards to the host because a `target` ref only means something in
    /// the client's page state; the hand-off parks on the person, and the
    /// wait - with no timeout - is the answer.
    async fn hand_off(&self, args: Value) -> Result<Vec<BrowserPart>, String> {
        // **An ask with no words is no ask**: a blank reason parks on the
        // person a prompt that says nothing, so it is refused here rather
        // than drawn as an empty row.
        let Some(reason) =
            args.get("reason").and_then(Value::as_str).filter(|reason| !reason.trim().is_empty())
        else {
            return Err("browser_hand_off needs `reason`: what the person should do".to_owned());
        };
        if args.get("tab").is_none() && args.get("index").is_some() {
            return Err(
                "browser_hand_off takes `tab`, the page id its listing prints first; `index` is \
                 gone"
                    .to_owned(),
            );
        }
        let tab = match args.get("tab") {
            Some(Value::String(tab)) if !tab.trim().is_empty() => {
                let tab = tab.trim();
                if !is_page_id(tab) {
                    return Err(format!(
                        "browser_hand_off needs `tab` as the page id browser_tabs prints first \
                         in its row: exactly 32 hex characters, not '{tab}'. If your tool list \
                         shows `tab` as a number, only a fresh session in this slot refreshes it."
                    ));
                }
                tab
            }
            Some(Value::String(_)) => return Err("a page id cannot be blank".to_owned()),
            Some(_) => {
                return Err(
                    "browser_hand_off needs `tab` as a page id string, not a number. If your \
                     tool list shows `tab` as a number it was recorded before forge addressed \
                     tabs by page id: a forge restart does not refresh it, and only a fresh \
                     session in this slot picks up the current schema."
                        .to_owned(),
                );
            }
            None => {
                return Err(
                    "browser_hand_off needs `tab`, the page id string of one of this session's \
                     tabs, from browser_tabs list"
                        .to_owned(),
                );
            }
        };
        match self.facade.hand_off(&self.slot, reason, tab).await? {
            HandOffEnding::Done => Ok(vec![BrowserPart::Text {
                text: "The person is done in the browser; carry on from where you left off."
                    .to_owned(),
            }]),
            HandOffEnding::NotNow => Err(
                "The person said not now; the browser is as it was. Ask them again later if you \
                 still need them on the page."
                    .to_owned(),
            ),
            // **The person says something is off**: their words are the
            // message beside this result, so the answer is a refusal that
            // tells the agent to address them and hand the page off again -
            // never "carry on".
            HandOffEnding::Feedback => {
                Err("The person says something is off. This is not approval: their words are the \
                  message beside this result. Address them and hand the page off again for \
                  another answer."
                    .to_owned())
            }
            // The waiter cannot outlive a drop that sends this, so seeing it
            // here would mean the registry and the waiter disagree.
            HandOffEnding::Abandoned => Err("The hand-off ended without an answer.".to_owned()),
        }
    }
}

/// A page id as `browser_tabs` prints it: the page's CDP target, 32 hex
/// characters. A stale seat's numeric schema has produced a digit run instead
/// (`DD241...` arrived as `241`), so anything of another shape is refused
/// before it can name a page.
fn is_page_id(tab: &str) -> bool {
    tab.len() == 32 && tab.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What a host's answer becomes on the tool's way back: one content block per
/// part, in order.
fn parts_output(parts: Vec<BrowserPart>) -> HostToolOutput {
    let blocks = parts
        .into_iter()
        .map(|part| match part {
            BrowserPart::Text { text } => HostToolBlock::Text(text),
            BrowserPart::Image { mime_type, bytes } => {
                HostToolBlock::Image { mime_type, data: bytes }
            }
        })
        .collect();
    HostToolOutput { blocks, is_error: false }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::facade::MockBrowserFacade;
    use serde_json::json;

    fn seat() -> SessionSlot {
        SessionSlot::from_str_for_test("caller")
    }

    /// A page id the way `browser_tabs` prints one - the CDP target, 32 hex
    /// characters. A short stand-in would now be refused by the shape check.
    const PAGE_ID: &str = "0123456789ABCDEF0123456789ABCDEF";

    /// The registered surface is the whole table, UNPREFIXED: a prompt
    /// written against a Playwright MCP server names `browser_navigate`, and
    /// a `browser__*` prefix or a renamed tool is a prompt that no longer
    /// resolves. Every name the table carries registers, and nothing else
    /// does.
    ///
    /// Sorted rather than in upstream's order, because the host hands its
    /// tools out of a map: what is pinned here is the SET that resolves,
    /// against the table read as a set too, so a tool added to one and not
    /// the other fails.
    #[test]
    fn the_whole_surface_registers_with_the_tables_names() {
        let mut registered: Vec<String> =
            BrowserTools::new(MockBrowserFacade::new().into_arc(), seat())
                .tools()
                .into_iter()
                .map(|spec| spec.name)
                .collect();
        registered.sort();
        let mut expected: Vec<&str> = specs::specs().iter().map(|spec| spec.name).collect();
        expected.sort_unstable();
        assert_eq!(
            registered, expected,
            "the registered names are the table's, and nothing else's"
        );
        assert!(
            registered.iter().all(|name| !name.contains("__")),
            "every browser tool crosses unprefixed: {registered:?}",
        );
    }

    /// **The three shapes the live capture corrected**, and the arguments
    /// this family adds beside upstream's - each transcribed independently
    /// of the table in [`specs`], so the two agreeing is the check rather
    /// than a shape pinned twice. A dropped argument here is a call the CLI
    /// refuses before it is ever sent; an extra one upstream does not have is
    /// a prompt that means something else here.
    #[test]
    fn the_corrected_shapes_and_the_added_arguments_are_what_the_capture_says() {
        const EXPECTED: &[(&str, &[&str], &[&str])] = &[
            // `scale` is REQUIRED on a screenshot, which the prose
            // transcription missed and the live schema does not.
            (
                "browser_take_screenshot",
                &["element", "target", "type", "filename", "fullPage", "scale"],
                &["scale"],
            ),
            // `filename` is on evaluate, which the prose transcription missed.
            ("browser_evaluate", &["element", "target", "function", "filename"], &["function"]),
            // And run_code_unsafe marks nothing required.
            ("browser_run_code_unsafe", &["code", "filename"], &[]),
            // Beyond upstream, on tools upstream already has.
            (
                "browser_click",
                &["element", "target", "doubleClick", "button", "modifiers", "force"],
                &["target"],
            ),
            ("browser_wait_for", &["time", "text", "textGone", "expression"], &[]),
        ];
        let all = specs::specs();
        for (name, properties, required) in EXPECTED {
            let spec = all
                .iter()
                .find(|spec| spec.name == *name)
                .unwrap_or_else(|| panic!("{name} is not on the surface"));
            let schema = &spec.schema;
            let mut got: Vec<&str> = schema["properties"]
                .as_object()
                .expect("a schema describes an object")
                .keys()
                .map(String::as_str)
                .collect();
            got.sort_unstable();
            let mut want: Vec<&str> = properties.to_vec();
            want.sort_unstable();
            assert_eq!(got, want, "{name}: the argument names are the capture's");

            let got_required: Vec<&str> = schema["required"]
                .as_array()
                .map_or_else(Vec::new, |list| list.iter().filter_map(Value::as_str).collect());
            assert_eq!(got_required, *required, "{name}: the required arguments are the capture's");
        }

        // **The two arguments this family adds sit beside upstream's rather
        // than replacing any**: `force` on the click, `expression` on the
        // wait.
        let click = all.iter().find(|spec| spec.name == "browser_click").expect("browser_click");
        assert_eq!(
            click.schema["properties"]["force"]["type"],
            json!("boolean"),
            "the click carries `force`: {}",
            click.schema,
        );
        assert_eq!(click.schema["required"], json!(["target"]), "and requires what upstream does");
        let wait =
            all.iter().find(|spec| spec.name == "browser_wait_for").expect("browser_wait_for");
        assert_eq!(
            wait.schema["properties"]["expression"]["type"],
            json!("string"),
            "the wait carries `expression`: {}",
            wait.schema,
        );
    }

    /// One tool of the table, by name: a test that names the tool it drives
    /// cannot be moved onto another one by a reordering of the surface.
    fn spec_named(name: &str) -> specs::ToolSpec {
        specs::specs()
            .into_iter()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("{name} is not on the surface"))
    }

    /// A call reaches the host with the arguments the CLI sent, and the
    /// caller's own slot rides along - the client shows who drives what.
    #[tokio::test]
    async fn a_call_carries_the_arguments_and_the_callers_slot() {
        let mock = Arc::new(MockBrowserFacade::new());
        let tool = BrowserTool {
            spec: spec_named("browser_navigate"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({"url": "https://example.com"})).await;

        assert!(!out.is_error, "the mock's answer is a result: {:?}", out.blocks);
        assert_eq!(
            mock.calls.lock().as_slice(),
            [("browser_navigate".to_owned(), json!({"url": "https://example.com"}))],
            "the host is asked for the tool the model called, with its arguments verbatim",
        );
        assert_eq!(
            mock.seats.lock().as_slice(),
            [seat()],
            "and for the seat that called, so a wrong slot cannot show the wrong session as the asker",
        );
        assert_eq!(
            out.blocks,
            vec![HostToolBlock::Text("done".to_owned())],
            "and the host's parts are what the tool returns",
        );
    }

    /// A refused call is a tool error naming the reason, not an empty result
    /// or a hang.
    #[tokio::test]
    async fn a_refused_call_is_a_tool_error_naming_the_reason() {
        let mock = Arc::new(MockBrowserFacade::new());
        *mock.answer.lock() = Err(crate::tools::facade::NO_BROWSER_HOST.to_owned());
        let tool = BrowserTool {
            spec: spec_named("browser_navigate"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({"url": "https://example.com"})).await;

        assert!(out.is_error, "the refusal is the call's failure");
        assert_eq!(
            out.blocks,
            vec![HostToolBlock::Text(crate::tools::facade::NO_BROWSER_HOST.to_owned())],
            "and it carries the reason a session can act on",
        );
    }

    /// **The end-host door belongs to the orchestrator.** It ends the browser host
    /// every session on the profile shares, so a thread is refused in words
    /// and the fleet is never asked; the project's orchestrator is the caller that
    /// can take every session's tabs.
    #[tokio::test]
    async fn the_end_host_door_is_the_orchestrators_and_reaches_the_fleet() {
        let mock = Arc::new(MockBrowserFacade::new());
        let thread = BrowserTool {
            spec: spec_named("browser_end_host"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = thread.call(json!({})).await;

        assert!(out.is_error, "a thread cannot end a host other sessions are using");
        assert!(mock.calls.lock().is_empty(), "the fleet is never asked");
        let refusal = match out.blocks.as_slice() {
            [HostToolBlock::Text(text)] => text.clone(),
            other => panic!("the refusal is one text block: {other:?}"),
        };
        assert!(refusal.contains("orchestrator"), "the refusal names who can end it: {refusal}");

        let orchestrator = BrowserTool {
            spec: spec_named("browser_end_host"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: SessionSlot::orchestrator("TestOrg", "test-project"),
        };

        let out = orchestrator.call(json!({})).await;

        assert!(!out.is_error, "the orchestrator's call reaches the fleet: {:?}", out.blocks);
        assert_eq!(
            mock.calls.lock().as_slice(),
            [("browser_end_host".to_owned(), json!({}))],
            "the door is the tool the fleet hears",
        );
    }

    /// A record capture: level, target and the event's fields as text.
    #[derive(Clone, Default)]
    struct Caught(std::sync::Arc<parking_lot::Mutex<Vec<(tracing::Level, String, String)>>>);

    #[derive(Default)]
    struct CaughtFields(String);

    impl tracing::field::Visit for CaughtFields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            use std::fmt::Write as _;
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            let _ = write!(&mut self.0, "{}={value:?}", field.name());
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Caught {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = CaughtFields::default();
            event.record(&mut fields);
            self.0.lock().push((
                *event.metadata().level(),
                event.metadata().target().to_owned(),
                fields.0,
            ));
        }
    }

    /// **A refused door leaves its trace.** The call record is what makes a
    /// refusal visible after the fact, so the orchestrator gate runs below it.
    #[tokio::test]
    async fn a_refused_end_host_call_is_recorded() {
        use tracing_subscriber::layer::SubscriberExt as _;
        let mock = Arc::new(MockBrowserFacade::new());
        let tool = BrowserTool {
            spec: spec_named("browser_end_host"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };
        let caught = Caught::default();
        let subscriber = tracing_subscriber::registry().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);

        let out = tool.call(json!({})).await;

        assert!(out.is_error, "the thread is refused");
        let records = caught.0.lock();
        assert!(
            records.iter().any(|(level, target, fields)| {
                *level == tracing::Level::DEBUG
                    && target == "forge_workspace::browser"
                    && fields.contains("event_name=\"browser_call\"")
                    && fields.contains("ok=false")
            }),
            "the refusal is recorded: {records:?}",
        );
    }

    /// An image the host answered with crosses as a host image block, bytes
    /// and all: a screenshot is a result, not a path a client has to go and
    /// open.
    #[tokio::test]
    async fn an_image_answer_crosses_as_an_image_block() {
        let mock = Arc::new(MockBrowserFacade::new());
        *mock.answer.lock() = Ok(vec![
            BrowserPart::Text { text: "captured".to_owned() },
            BrowserPart::Image { mime_type: "image/png".to_owned(), bytes: vec![1, 2] },
        ]);
        let tool = BrowserTool {
            spec: spec_named("browser_take_screenshot"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({})).await;

        assert_eq!(
            out.blocks,
            vec![
                HostToolBlock::Text("captured".to_owned()),
                HostToolBlock::Image { mime_type: "image/png".to_owned(), data: vec![1, 2] },
            ],
            "the parts cross in order, the image's bytes with them",
        );
    }

    /// The hand-off is the one tool that does not forward: it parks on the
    /// person, and what comes back to the model is the ending - Done means
    /// carry on.
    #[tokio::test]
    async fn a_hand_off_parks_on_the_person_and_a_done_answers_it() {
        let mock = Arc::new(MockBrowserFacade::new());
        let tool = BrowserTool {
            spec: spec_named("browser_hand_off"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({ "reason": "solve the CAPTCHA", "tab": PAGE_ID })).await;

        assert!(!out.is_error, "{:?}", out.blocks);
        assert!(
            mock.calls.lock().is_empty(),
            "the hand-off never reaches the browser: the person is the ask, not the tool",
        );
        assert_eq!(
            mock.hand_offs.lock().as_slice(),
            [("solve the CAPTCHA".to_owned(), PAGE_ID.to_owned())],
            "the reason and the tab cross to the park verbatim",
        );
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("carry on"), "Done tells the model to carry on: {text}");
    }

    /// A decline is a tool error with the person's answer in it, so the model
    /// reads it as "not this way" rather than as a success.
    #[tokio::test]
    async fn a_hand_off_decline_is_a_tool_error() {
        let mock = Arc::new(MockBrowserFacade::new());
        *mock.hand_off_answer.lock() = Ok(HandOffEnding::NotNow);
        let tool = BrowserTool {
            spec: spec_named("browser_hand_off"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({ "reason": "sign in", "tab": PAGE_ID })).await;

        assert!(out.is_error, "{:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("said not now"), "{text}");
        assert!(text.contains("Ask them again later"), "{text}");
    }

    /// **A message from the person is a refusal**, not a decline: the agent
    /// reads it as "the person says something is off", addresses their words,
    /// and hands the page off again for another answer. It never reads as a
    /// decline of the page and never tells the agent to carry on.
    #[tokio::test]
    async fn a_hand_off_feedback_is_a_refusal() {
        let mock = Arc::new(MockBrowserFacade::new());
        *mock.hand_off_answer.lock() = Ok(HandOffEnding::Feedback);
        let tool = BrowserTool {
            spec: spec_named("browser_hand_off"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({ "reason": "sign in", "tab": PAGE_ID })).await;

        assert!(out.is_error, "{:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("not approval"), "the answer names the refusal: {text}");
        assert!(text.contains("message beside this result"), "the words are named: {text}");
        assert!(text.contains("hand the page off again"), "and the next move: {text}");
        assert!(!text.contains("carry on"), "and never tells the model to carry on: {text}");
    }

    /// No tab is the call's own mistake too: the person is asked to look at
    /// one tab, and a hand-off that named none would raise the wrong page.
    #[tokio::test]
    async fn a_hand_off_without_a_tab_is_refused() {
        let mock = Arc::new(MockBrowserFacade::new());
        let tool = BrowserTool {
            spec: spec_named("browser_hand_off"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({ "reason": "sign in" })).await;

        assert!(out.is_error, "{:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("`tab`"), "{text}");
        assert!(mock.hand_offs.lock().is_empty(), "and nothing was parked");
    }

    /// **A page id is a string, and the field an upgrade retired is named.**
    /// A resumed seat's catalogue predates both changes, and a number must not
    /// be read as a missing argument. **A stale seat's numeric tab fails by
    /// name, with its recovery**: a resumed session's tool list is the one
    /// recorded in its transcript, where `tab` was a number, and under it a
    /// model has sent the digit run inside a page id (`DD241...` became `241`).
    /// Only a fresh session refreshes the list.
    #[tokio::test]
    async fn a_hand_off_requires_a_page_id_string_and_names_the_retired_field() {
        let mock = Arc::new(MockBrowserFacade::new());
        let tool = BrowserTool {
            spec: spec_named("browser_hand_off"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let numeric = tool.call(json!({ "reason": "sign in", "tab": 2 })).await;
        assert!(numeric.is_error, "{:?}", numeric.blocks);
        let text = crate::test_support::block_text(&numeric.blocks[0]);
        assert!(text.contains("page id string"), "{text}");
        assert!(text.contains("not a number"), "{text}");

        let stale = tool.call(json!({ "reason": "look", "tab": 241 })).await;
        assert!(stale.is_error, "{:?}", stale.blocks);
        let text = crate::test_support::block_text(&stale.blocks[0]);
        assert!(text.contains("page id string"), "{text}");
        assert!(text.contains("not a number"), "{text}");
        assert!(text.contains("fresh session in this slot"), "{text}");

        let retired = tool.call(json!({ "reason": "sign in", "index": 2 })).await;
        assert!(retired.is_error, "{:?}", retired.blocks);
        let text = crate::test_support::block_text(&retired.blocks[0]);
        assert!(text.contains("`index` is gone"), "{text}");

        // **A blank string is its own refusal**, not a number by another name.
        let blank = tool.call(json!({ "reason": "sign in", "tab": "   " })).await;
        assert!(blank.is_error, "{:?}", blank.blocks);
        let text = crate::test_support::block_text(&blank.blocks[0]);
        assert!(text.contains("cannot be blank"), "{text}");
        assert!(mock.hand_offs.lock().is_empty(), "and nothing was parked");
    }

    /// **A tab that is not a page id is refused, not looked up.** The same
    /// stale schema drove a model to send a digit run; a value of another
    /// shape - short, long or non-hex - must fail before any tab is searched
    /// or parked, and its refusal names the fresh-session recovery.
    #[tokio::test]
    async fn a_tab_that_is_not_a_page_id_is_refused_by_name() {
        let mock = Arc::new(MockBrowserFacade::new());
        let tool = BrowserTool {
            spec: spec_named("browser_hand_off"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let long = format!("{PAGE_ID}0");
        let non_hex = format!("ZZ{}", &PAGE_ID[2..]);
        for tab in ["241", &PAGE_ID[..31], long.as_str(), non_hex.as_str()] {
            let out = tool.call(json!({ "reason": "look", "tab": tab })).await;
            assert!(out.is_error, "{tab}: {:?}", out.blocks);
            let text = crate::test_support::block_text(&out.blocks[0]);
            assert!(text.contains("32 hex"), "{tab}: {text}");
            assert!(text.contains(tab), "the refused value is named: {tab}: {text}");
            assert!(text.contains("fresh session in this slot"), "{tab}: {text}");
        }
        assert!(mock.hand_offs.lock().is_empty(), "and nothing was parked");
    }

    /// **A page id is trimmed before it parks.** A listing an agent copied
    /// with a stray space must not send the person to a page nobody named.
    #[tokio::test]
    async fn a_hand_off_trims_its_page_id() {
        let mock = Arc::new(MockBrowserFacade::new());
        let tool = BrowserTool {
            spec: spec_named("browser_hand_off"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({ "reason": "sign in", "tab": format!(" {PAGE_ID} ") })).await;

        assert!(!out.is_error, "{:?}", out.blocks);
        assert_eq!(
            mock.hand_offs.lock().as_slice(),
            [("sign in".to_owned(), PAGE_ID.to_owned())],
            "the trimmed id is what parks",
        );
    }

    /// A blank reason is no reason: it would park an ask that says nothing to
    /// the person, so the call is refused before anything reaches them; **no
    /// reason at all is the call's own mistake** too, answered before anything
    /// parks.
    #[tokio::test]
    async fn a_hand_off_with_a_blank_reason_is_refused() {
        let mock = Arc::new(MockBrowserFacade::new());
        let tool = BrowserTool {
            spec: spec_named("browser_hand_off"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({ "reason": "   ", "tab": PAGE_ID })).await;
        assert!(out.is_error, "{:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("`reason`"), "{text}");

        let out = tool.call(json!({})).await;
        assert!(out.is_error, "{:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("`reason`"), "{text}");
        assert!(mock.hand_offs.lock().is_empty(), "and nothing was parked");
    }

    /// A stream nobody can answer on fails closed with the named reason
    /// rather than parking the session on a prompt no view can draw.
    #[tokio::test]
    async fn a_hand_off_that_cannot_be_shown_fails_closed() {
        let mock = Arc::new(MockBrowserFacade::new());
        *mock.hand_off_answer.lock() =
            Err("no attached client can show the browser hand-off".to_owned());
        let tool = BrowserTool {
            spec: spec_named("browser_hand_off"),
            facade: Arc::clone(&mock) as Arc<dyn BrowserFacade>,
            slot: seat(),
        };

        let out = tool.call(json!({ "reason": "sign in", "tab": PAGE_ID })).await;

        assert!(out.is_error, "{:?}", out.blocks);
        let text = crate::test_support::block_text(&out.blocks[0]);
        assert!(text.contains("no attached client"), "{text}");
    }
}
