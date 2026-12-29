//! The host-native tool catalogue forge builds per session and declares to
//! the built-in (`forge`) engine.
//!
//! One catalogue, grouped by submodule: the modules that stay in this crate
//! own the agents core, the task board, Gotify, the caller context, and the
//! review and voice families; the rest live with the integration or leaf
//! that owns them and answer through
//! [`forge_tools::native::host::HostToolProvider`]. The catalogue crosses to
//! the engine through [`forge_sdk::host_tools::HostToolProvider`], which
//! declares the instructions and every tool and answers one call in process.
//!
//! - `agents` - every session reaches every other by its slot: `list`,
//!   `send_message`, `whoami` and `handoff` for any caller, plus `spawn`,
//!   `despawn`, `update` and `capacity` for an orchestrator.
//! - `tasks` - the caller's own project's live task list.
//! - `gotify` - the caller's own Gotify subscriptions.
//! - `review` - the review-conversation loop (list / get / reply / resolve).
//! - `voice` - `say`: one utterance spoken aloud to the person listening to
//!   the seat.
//! - `browser` (`forge-browser`) - the Playwright tool surface, forwarded to
//!   the server's browser fleet.
//! - `terminal` (`forge-terminal`) - the seat's own PTY, driven by bytes and
//!   keys.
//! - `systemone` (`forge-system-one`) - the decision tools (`ask_noul`,
//!   `ask_choice`, `ask_score`). Always offered; an unconfigured
//!   `[systemone]` answers the not-configured refusal from its tools.
//! - `documents` (`forge-tools`) - the document hand-off: a session hands
//!   the person at a client a document that opens in the client's own
//!   viewer.
//! - `settings` (`forge-tools`) - forge's own configuration (`index`, `get`,
//!   `set`, `unset`), with every write held for the reader's approval.
//! - `cron` (`forge-tools`) - the caller's own durable crons.
//! - `slack` (`forge-tools`) - the caller's own Slack subscriptions, reads
//!   and held outbound actions.
//! - `vault` (`forge-tools`) - the Vaultwarden family: search, read with a
//!   reveal, create, update, soft-delete and restore items, compute TOTP
//!   codes, move attachments, and manage folders. Every call is held for
//!   the reader's approval. Always offered; an absent `[vault]` answers the
//!   not-configured refusal from its tools.
//!
//! Tool surface depends on the calling session's kind:
//!
//! - **Orchestrator** sessions (project orchestrators, including project
//!   sessions another agent spawned) see all eight `agents__*` verbs and the
//!   orchestrator-only `tasks__*` verbs. An orchestrator is the only role
//!   that can spawn, despawn, update or read capacity, because each of
//!   those acts on the caller's own project.
//! - **Thread** sessions see the four shared verbs and none of the
//!   orchestrator-only ones. The reach is the same: a thread may address any
//!   other session by its slot, its own orchestrator and siblings included. A
//!   handoff is shared because a seat is its own to hand over.
//!
//! The tools are named bare (`agents__whoami`, `tasks__update`,
//! `browser_navigate`, `systemone__ask_noul`, `voice__say`), as the engine
//! declares its own host tools.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use forge_browser::tools::facade::BrowserFacade;
use forge_system_one::tools::facade::SystemOneFacade;
use forge_terminal::tools::facade::TerminalFacade;
use forge_tools::documents::facade::DocumentFacade;
use forge_tools::native::host::{HostTool, HostToolProvider, HostToolSpec, ToolList};
use forge_tools::settings::facade::SettingsFacade;
use forge_tools::vault::VaultFacade;

use crate::SessionSlot;
use crate::mcp::agents::facade::AgentDispatcher;
use crate::mcp::gotify::facade::GotifyFacade;
use crate::mcp::peers::facade::WorkspaceFacade;
use crate::mcp::review::facade::ReviewFacade;
use crate::mcp::tasks::facade::TasksFacade;
use crate::mcp::threads::facade::ThreadFacade;
use crate::protocol::SessionKind;

pub mod agents;
pub(crate) mod caller_context;
pub mod gotify;
pub mod peers;
pub mod review;
#[cfg(test)]
mod slack_host_tests;
pub mod tasks;
#[cfg(test)]
pub(crate) mod test_support;
pub mod threads;
pub mod voice;

/// A set of host tool providers and the instructions that ride beside them,
/// ready to be built into one [`Catalogue`].
pub struct HostToolSet {
    providers: Vec<Arc<dyn HostToolProvider>>,
    instructions: Option<String>,
}

impl HostToolSet {
    pub(crate) fn new() -> Self {
        Self { providers: Vec::new(), instructions: None }
    }

    pub(crate) fn instructions(mut self, text: &str) -> Self {
        self.instructions = Some(text.to_owned());
        self
    }

    pub(crate) fn tool<T: HostTool + 'static>(mut self, tool: T) -> Self {
        self.providers.push(Arc::new(ToolList::new(vec![Arc::new(tool)])));
        self
    }

    pub(crate) fn provider(mut self, provider: Arc<dyn HostToolProvider>) -> Self {
        self.providers.push(provider);
        self
    }

    /// Flatten every provider's tools in registration order, sort them by
    /// name and keep the first of any duplicate name, warning about the
    /// repeat. Each provider's own `deferred` flag rides through untouched;
    /// the workspace catalogue pins every declared tool deferred in its own
    /// test rather than overwriting the family's declaration here.
    ///
    /// The declaration is built once here, and the declared name to owning
    /// provider index records the same first-wins choice the dedupe makes,
    /// so `Catalogue::call` dispatches to the owner alone and moves the
    /// input instead of cloning it for every provider in the set.
    pub(crate) fn build(self) -> Arc<Catalogue> {
        let mut specs: Vec<HostToolSpec> = Vec::new();
        let mut owners: HashMap<String, usize> = HashMap::new();
        for (index, provider) in self.providers.iter().enumerate() {
            for spec in provider.tools() {
                owners.entry(spec.name.clone()).or_insert(index);
                specs.push(spec);
            }
        }
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        let mut seen = BTreeSet::new();
        let mut tools = Vec::with_capacity(specs.len());
        for spec in specs {
            if !seen.insert(spec.name.clone()) {
                tracing::warn!(
                    target: "forge_workspace::mcp",
                    event_name = "duplicate_host_tool_name",
                    name = %spec.name,
                    "two host tool providers declare the same tool name; keeping the first",
                );
                continue;
            }
            tools.push(spec);
        }
        let declaration = forge_sdk::host_tools::HostToolsDeclaration {
            instructions: self.instructions,
            tools: tools
                .into_iter()
                .map(|tool| forge_sdk::host_tools::HostToolDecl {
                    name: tool.name,
                    description: tool.description,
                    input_schema: tool.input_schema,
                    deferred: tool.deferred,
                })
                .collect(),
        };
        Arc::new(Catalogue { declaration, providers: self.providers, owners })
    }
}

/// One session's whole host-native tool surface: the declaration built once
/// at composition, the providers the calls are dispatched to, and the
/// declared name to owning-provider index the dedupe selected.
pub struct Catalogue {
    declaration: forge_sdk::host_tools::HostToolsDeclaration,
    providers: Vec<Arc<dyn HostToolProvider>>,
    owners: HashMap<String, usize>,
}

impl Catalogue {
    /// Every tool name the catalogue declares, sorted alphabetically.
    pub(crate) fn tool_names(&self) -> Vec<String> {
        self.declaration.tools.iter().map(|tool| tool.name.clone()).collect()
    }
}

#[async_trait::async_trait]
impl forge_sdk::host_tools::HostToolProvider for Catalogue {
    fn declaration(&self) -> &forge_sdk::host_tools::HostToolsDeclaration {
        &self.declaration
    }

    async fn call(
        &self,
        name: &str,
        input: serde_json::Value,
    ) -> forge_sdk::host_tools::HostToolReply {
        let Some(provider) = self.owners.get(name).and_then(|&owner| self.providers.get(owner))
        else {
            return forge_sdk::host_tools::reply_error(format!("no host tool claims `{name}`"));
        };
        match provider.call(name, input).await {
            Some(Ok(output)) => output.into_reply(),
            Some(Err(message)) => forge_sdk::host_tools::reply_error(message),
            None => forge_sdk::host_tools::reply_error(format!("no host tool claims `{name}`")),
        }
    }
}

/// The facades one session's catalogue is composed from: the agents pair
/// plus one per tool family.
pub struct ForgeServerFacades {
    pub workspace: Arc<dyn WorkspaceFacade>,
    pub threads: Arc<dyn ThreadFacade>,
    pub browser: Arc<dyn BrowserFacade>,
    pub terminal: Arc<dyn TerminalFacade>,
    pub documents: Arc<dyn DocumentFacade>,
    pub review: Arc<dyn ReviewFacade>,
    /// The cron family's tools. The family owns its provider and every
    /// composition supplies one - there is no disabled-cron shape to fall
    /// through.
    pub cron: Arc<dyn HostToolProvider>,
    pub gotify: Arc<dyn GotifyFacade>,
    /// The Slack family's tools. The family owns its provider and every
    /// composition supplies one - a file with no `[[slack]]` entry still
    /// advertises the tools, which answer the refusal themselves.
    pub slack: Arc<dyn HostToolProvider>,
    pub settings: Arc<dyn SettingsFacade>,
    pub tasks: Arc<dyn TasksFacade>,
    pub systemone: Option<Arc<dyn SystemOneFacade>>,
    pub voice: Arc<crate::voice::VoiceService>,
    /// The vault family's facade, `None` when `[vault]` is absent. The tools
    /// are always offered; an absent session answers the not-configured
    /// refusal from its tools.
    pub vault: Option<Arc<dyn VaultFacade>>,
}

/// Build the per-session host-native tool catalogue for the calling
/// session's [`SessionKind`]:
///
/// - [`SessionKind::Orchestrator`] gets all eight `agents__*` verbs and the
///   orchestrator-only `tasks__*` verbs.
/// - [`SessionKind::Thread`] gets the four shared `agents__*` verbs and the
///   any-caller `tasks__*` verbs.
///
/// No family is gated by configuration: `systemone` and `vault` always
/// advertise their tools, and an unconfigured session answers the
/// not-configured refusal from the tool itself. `review`, `cron`, `tasks`,
/// `gotify`, `slack` and `voice` register for both kinds - unlike the four
/// orchestrator-only `agents__*` verbs. What each acts on is scoped rather
/// than gated on session kind: a review conversation belongs to a project
/// and branch, crons and subscriptions to the caller that made them, and
/// tasks to the caller's project.
///
/// `slot` is the calling session's slot. Each tool holds its own clone of
/// it, which is safe because a slot is stable across `/new` and `/resume` -
/// those swap the occupant and leave the slot alone.
pub fn build_forge_catalogue(
    facades: ForgeServerFacades,
    slot: &SessionSlot,
    kind: SessionKind,
) -> Arc<Catalogue> {
    let ForgeServerFacades {
        workspace,
        threads,
        browser,
        terminal,
        documents,
        review,
        cron,
        gotify,
        slack,
        settings,
        tasks,
        systemone,
        voice,
        vault,
    } = facades;
    let mut builder = HostToolSet::new();
    let dispatcher = Arc::new(AgentDispatcher::new(workspace, threads.clone()));
    builder = agents::add_shared_tools(builder, dispatcher, slot.clone());
    if matches!(kind, SessionKind::Orchestrator) {
        builder = agents::add_orchestrator_tools(builder, threads, slot.clone());
    }
    // Unconditional for both kinds: the browser is the SERVER's fleet rather
    // than a per-project scope, so every session may drive it, and a server
    // with no host answers with its own sentence rather than a tool that
    // varies by who is running. The one exception is `browser_end_host`: every
    // session is offered it, and only an orchestrator may use it, because it
    // ends a host every session on the profile shares.
    builder =
        builder.provider(Arc::new(forge_browser::tools::BrowserTools::new(browser, slot.clone())));
    // Unconditional for the same reason: the terminal is one per seat on the
    // machine, not a per-project scope, and it carries no approval gate -
    // Bash through the CLI already reaches the shell here.
    builder = builder
        .provider(Arc::new(forge_terminal::tools::TerminalTools::new(terminal, slot.clone())));
    // Unconditional for the same reason: a hand-off reads the caller's own
    // tree, so every session may hand a document and no project has anything
    // to withhold. Review is always offered, so the hand-off's answer can
    // tell the reader to read the review back.
    builder = builder
        .provider(Arc::new(forge_tools::documents::DocumentTools::new(documents, slot.clone())));
    // Unconditional for the same reason: the config is every session's own
    // environment, so no project has anything to withhold and every write is
    // held for the reader regardless.
    builder = builder
        .provider(Arc::new(forge_tools::settings::SettingsTools::new(settings, slot.clone())));
    builder = review::add_tools(builder, review, slot.clone());
    // The family owns its provider; the host only registers it.
    builder = builder.provider(cron);
    builder = gotify::add_tools(builder, gotify, slot.clone());
    builder =
        tasks::add_tools(builder, tasks, slot.clone(), matches!(kind, SessionKind::Orchestrator));
    // Always offered: an unconfigured `[systemone]` answers the
    // not-configured refusal from its tools rather than vanishing.
    let systemone: Arc<dyn SystemOneFacade> = match systemone {
        Some(facade) => facade,
        None => Arc::new(forge_system_one::tools::facade::UnavailableSystemOne::new()),
    };
    builder = builder.provider(Arc::new(forge_system_one::tools::SystemOneTools::new(systemone)));
    // The family owns its provider; the host only registers it.
    builder = builder.provider(slack);
    // Always offered: a switched-off `[tts]` answers the refusal from its
    // tools rather than vanishing.
    builder = voice::add_tools(builder, voice, slot.clone());
    // Always offered: an absent `[vault]` answers the not-configured refusal
    // from its tools rather than vanishing.
    let vault: Arc<dyn VaultFacade> = match vault {
        Some(facade) => facade,
        None => Arc::new(forge_tools::vault::facade::UnavailableVaultFacade::new()),
    };
    builder
        .provider(Arc::new(forge_tools::vault::VaultTools::new(vault, slot.clone())))
        .instructions(TASK_BOARD_INSTRUCTIONS)
        .build()
}

/// What every session is told about the board at session start, through
/// the protocol's `instructions` field - the channel that reaches the
/// model without a tool call. Claude Code truncates it at 2048
/// characters, so the critical half leads; the shipped-text gate (rule
/// 17) covers the wording.
pub(crate) const TASK_BOARD_INSTRUCTIONS: &str = "\
The board is for running work: a landed row with no children or epic is deleted, not \
completed; a landed epic child stays completed for `to close` (verify=user child waits). \
Claim unassigned rows; one in progress per thread. tasks__update each change, link PRs. \
tasks__wait kinds: user (question for user, orchestrator-only: a requested hold, \
ambiguous after decision model/peers/review, or a review owed on return), dependency \
(tasks, ids in `on`), resource (account/CI/box), orchestrator (thread block, or hand-over \
wait to its cut's merge/close); ask: decision, clarification, exception, teaching. \
Ack/snooze: the person's acts; no tool writes them. An orchestrator who can continue but \
wants the person's review raises a user wait - prose is not a surface; a thread's four \
direct cases: ask directly, not on the board (a look: screenshots or measured evidence, \
no hand-off, ask (`AskUserQuestion`, approve/send back); the thread tells its orchestrator \
to record the quoted approve (`tasks__approve`, not a decision); a send-back: the row's \
existing detail with the user's words composed onto it, re-sent whole (`tasks__get` \
first) as the row moves back to in_progress with `tasks__update`, then the owner told to \
resume with `agents__send_message`); every other ask: a board row with `due` (kept on \
park); while `due` runs re-surface unparked, unsnoozed asks with \
`tasks__raise`; once passed (parked, snoozed, or not): escalate/reask: owner asks \
(`AskUserQuestion`), records `tasks__answer`; expire cancels; a drive-named forgotten \
ack too. **Urgency**: the orchestrator mints `tasks__wait` first for a needed-now ask, \
telling its thread to ask; owner asks directly (`AskUserQuestion`, `tasks__answer`); others \
wait, blocked, not annotated. tasks__create, except a cut-scope defect its thread fixes; \
others -> issues; nothing deferred. A verify=user row completes on the look: \
completing/`waiting` mints the park; gate on the row, not an epic; ROOT completion closes it, \
archiving the tree. Chase an over-estimate once; answer with an update.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::gotify::facade::MockGotifyFacade;
    use crate::mcp::peers::facade::MockWorkspaceFacade;
    use crate::mcp::review::facade::MockReviewFacade;
    use crate::mcp::tasks::facade::MockTasksFacade;
    use crate::mcp::threads::facade::MockThreadFacade;
    use forge_browser::tools::facade::MockBrowserFacade;
    use forge_sdk::host_tools::HostToolProvider;
    use forge_system_one::tools::facade::MockSystemOneFacade;
    use forge_tools::cron::facade::MockCronFacade;
    use forge_tools::documents::facade::MockDocumentFacade;
    use forge_tools::settings::facade::MockSettingsFacade;
    use forge_tools::slack::SlackTools;
    use forge_tools::slack::facade::MockSlackFacade;
    use forge_tools::vault::VaultFacade;
    use tracing_subscriber::layer::SubscriberExt as _;

    fn fake_key(s: &str) -> SessionSlot {
        SessionSlot::from_str_for_test(s)
    }

    /// The configured shape: a systemone client and a vault session exist.
    fn catalogue(kind: SessionKind) -> Arc<Catalogue> {
        catalogue_with(
            kind,
            Some(MockSystemOneFacade::new().into_arc()),
            Some(Arc::new(forge_tools::vault::MockVaultFacade::new()) as Arc<dyn VaultFacade>),
            silent_voice(),
        )
    }

    /// One catalogue over the test facades, with the three configurable
    /// families passed in so a test can leave any of them unconfigured.
    fn catalogue_with(
        kind: SessionKind,
        systemone_facade: Option<Arc<dyn SystemOneFacade>>,
        vault_facade: Option<Arc<dyn VaultFacade>>,
        voice: Arc<crate::voice::VoiceService>,
    ) -> Arc<Catalogue> {
        build_forge_catalogue(
            ForgeServerFacades {
                workspace: MockWorkspaceFacade::new().into_arc(),
                threads: MockThreadFacade::new().into_arc(),
                browser: MockBrowserFacade::new().into_arc(),
                terminal: forge_terminal::tools::facade::MockTerminalFacade::new().into_arc(),
                documents: MockDocumentFacade::new().into_arc(),
                review: MockReviewFacade::new().into_arc(),
                cron: Arc::new(forge_tools::cron::CronTools::new(
                    MockCronFacade::new().into_arc(),
                    SessionSlot::from_str_for_test("caller"),
                )),
                gotify: MockGotifyFacade::new().into_arc(),
                slack: Arc::new(SlackTools::new(
                    MockSlackFacade::new().into_arc(),
                    SessionSlot::from_str_for_test("caller"),
                )),
                settings: MockSettingsFacade::new().into_arc(),
                tasks: MockTasksFacade::new().into_arc(),
                systemone: systemone_facade,
                voice,
                vault: vault_facade,
            },
            &fake_key("test"),
            kind,
        )
    }

    /// Claude Code truncates server instructions at 2048 characters, so
    /// the board's contract has to fit whole - a truncated tail would drop
    /// whatever came last, which is why the critical half leads.
    #[test]
    fn the_task_instructions_fit_the_client_cap() {
        assert!(
            TASK_BOARD_INSTRUCTIONS.len() < 2048,
            "the instructions are {} characters; the client truncates at 2048",
            TASK_BOARD_INSTRUCTIONS.len(),
        );
    }

    /// The catalogue hands the board contract to every session through its
    /// declaration's instructions slot.
    #[test]
    fn the_built_catalogue_carries_the_task_instructions() {
        for kind in [SessionKind::Orchestrator, SessionKind::Thread] {
            let catalogue = catalogue(kind);
            let declaration = catalogue.declaration();
            assert_eq!(
                declaration.instructions.as_deref(),
                Some(TASK_BOARD_INSTRUCTIONS),
                "the catalogue declares the board's contract for {kind:?}",
            );
        }
    }

    /// **The served catalogue carries the completion claim (#3194).** A
    /// session can only state `evidence` if the catalogue it receives
    /// offers the field, so what the spawn's own build declares is pinned
    /// here for both write tools and both session kinds: the description
    /// prose naming `evidence` while the schema omits it would leave every
    /// completion refused with nowhere to put the claim.
    #[test]
    fn the_served_catalogue_offers_evidence_on_both_task_write_tools() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            let catalogue = catalogue(kind);
            let declaration = catalogue.declaration();
            for name in ["tasks__update", "tasks__create"] {
                let spec = declaration
                    .tools
                    .iter()
                    .find(|spec| spec.name == name)
                    .unwrap_or_else(|| panic!("{name} is served for {kind:?}"));
                let properties = &spec.input_schema["properties"];
                let evidence = properties
                    .get("evidence")
                    .unwrap_or_else(|| panic!("{name} serves `evidence` for {kind:?}: {spec:?}"));
                for field in ["commit", "repo", "path", "orchestrator_verified", "excerpt"] {
                    assert!(
                        evidence["properties"].get(field).is_some(),
                        "{name}'s served `evidence` carries `{field}` for {kind:?}: {evidence}",
                    );
                }
            }
        }
    }

    /// **The served catalogue carries every field a wait can carry.** The
    /// orchestrator's ask, its question and a dependency's `on` were reported as
    /// never reaching the server (2026-11-29), so what a session is
    /// offered is pinned here, for both session kinds, the same way
    /// `evidence` is. A field missing from this list is one a call cannot
    /// carry: some are optional and a write without them lands, but the
    /// ones a shape needs - `question`, `on`, `version` - are refused with
    /// nowhere to put them, while a missing `ask` reads as a decision.
    #[test]
    fn the_served_catalogue_offers_every_tasks_wait_field() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            let catalogue = catalogue(kind);
            let declaration = catalogue.declaration();
            let spec = declaration
                .tools
                .iter()
                .find(|spec| spec.name == "tasks__wait")
                .unwrap_or_else(|| panic!("tasks__wait is served for {kind:?}"));
            let properties = &spec.input_schema["properties"];
            for field in [
                "id", "kind", "detail", "on", "ask", "question", "options", "class", "due",
                "default", "version",
            ] {
                assert!(
                    properties.get(field).is_some(),
                    "tasks__wait serves `{field}` for {kind:?}: {spec:?}",
                );
            }
            assert_eq!(
                spec.input_schema["required"],
                serde_json::json!(["id", "kind", "version"]),
                "what the wait requires is served too ({kind:?})",
            );
            assert_eq!(
                properties["ask"]["enum"],
                serde_json::json!(["decision", "clarification", "exception", "teaching"]),
                "the ask kinds are served ({kind:?})",
            );
        }
    }

    /// The board contract in the always-on block: the parking rule and the
    /// wait kinds, the at-convenience channel, the person's own acts, the
    /// look sequence, the authoring-thread carve-out, the board's shape and
    /// its epic archive, the minted user gate, the unassigned-row claim and
    /// the blocker-set dependency shape. The block opens by naming the
    /// board, so no sentence hangs on an antecedent a trim dropped.
    #[test]
    fn the_task_instructions_carry_the_attention_rule() {
        assert!(
            TASK_BOARD_INSTRUCTIONS.starts_with("The board is for running work:"),
            "the instructions open by naming the board, so no sentence hangs on an antecedent \
             the trim dropped: {TASK_BOARD_INSTRUCTIONS}",
        );
        let clauses: &[(&[&str], &str)] = &[
            (
                &[
                    "a requested hold",
                    "ambiguous after decision model/peers/review",
                    "a review owed on return",
                ],
                "the parking test rides the kind: user clause, channels and bar together",
            ),
            (
                &["question for user", "orchestrator-only"],
                "the user wait is the orchestrator's to mint",
            ),
            (
                &[
                    "can continue",
                    "person's review",
                    "raises a user wait",
                    "prose is not a surface",
                ],
                "the at-convenience channel rides the same rule",
            ),
            (
                &[
                    "four direct cases",
                    "ask directly",
                    "not on the board",
                    "a look",
                    "screenshots or measured evidence",
                    "no hand-off",
                    "`AskUserQuestion`",
                    "quoted approve",
                    "`tasks__approve`",
                    "a send-back",
                    "composed onto it",
                    "re-sent whole",
                    "`tasks__get` first",
                    "in_progress",
                    "`tasks__update`",
                    "`agents__send_message`",
                ],
                "a thread's four direct cases are asked directly, not raised on the board",
            ),
            (
                &["every other ask", "a board row with `due`", "kept on park"],
                "the board rows carry every other ask with its waiting period",
            ),
            (
                &["orchestrator (thread block", "hand-over wait to its cut's merge/close"],
                "the wait-kind list names every kind, the hand-over wait included",
            ),
            (
                &["while `due` runs", "unparked, unsnoozed", "`tasks__raise`"],
                "re-surfacing is a tool call on an unparked, unsnoozed ask, not report-line prose",
            ),
            (
                &[
                    "once passed",
                    "escalate/reask",
                    "owner asks",
                    "`AskUserQuestion`",
                    "`tasks__answer`",
                    "expire cancels",
                    "drive-named forgotten ack",
                ],
                "a passed waiting period runs its default and a named forgotten ack has the \
                 row's owner ask directly",
            ),
            (
                &[
                    "**Urgency**",
                    "orchestrator mints `tasks__wait`",
                    "`tasks__wait` first for a needed-now ask",
                    "telling its thread to ask",
                    "owner asks directly",
                    "`AskUserQuestion`",
                    "`tasks__answer`",
                    "blocked, not annotated",
                ],
                "the urgency rule names the minting actor, the holding-thread tell, and the \
                 row's owner as the asker",
            ),
            (
                &["verify=user row completes on the look"],
                "the look sequence: the completion waits on the look",
            ),
            (
                &["completing/`waiting`", "mints the park"],
                "the look sequence: completing or moving into waiting parks",
            ),
            (
                &["Ack/snooze: the person's acts", "no tool writes them"],
                "the ack and snooze rule is in the always-on block",
            ),
            (&["decision, clarification, exception, teaching"], "the four ask kinds are named"),
            (
                &["tasks__create", "a cut-scope defect its thread fixes", "others -> issues"],
                "the filing clause carries the authoring-thread carve-out",
            ),
            (&["nothing deferred"], "the deferral ban covers everything outside the cut"),
            (
                &[
                    "no children or epic",
                    "deleted, not completed",
                    "a landed epic child",
                    "stays completed for `to close`",
                    "verify=user child waits",
                ],
                "the instructions name the board's shape",
            ),
            (
                &["ROOT completion closes it", "archiving the tree"],
                "the instructions state the archive that closes an epic",
            ),
            (&["gate on the row, not an epic"], "the instructions state where the user gate lives"),
            (
                &["Claim unassigned rows", "one in progress per thread"],
                "the instructions scope the claim to unassigned rows",
            ),
            (&["dependency (tasks", "ids in `on`"], "the instructions state the blocker-set shape"),
        ];
        for (tokens, reason) in clauses {
            for &token in *tokens {
                assert!(
                    TASK_BOARD_INSTRUCTIONS.contains(token),
                    "the board contract drops `{token}` ({reason}): {TASK_BOARD_INSTRUCTIONS}",
                );
            }
        }
        let look_at = TASK_BOARD_INSTRUCTIONS
            .find("(a look: screenshots or measured evidence")
            .expect("the board contract carries the look parenthetical");
        let passes_at = TASK_BOARD_INSTRUCTIONS
            .find("once passed")
            .expect("the board contract carries the passed-period default");
        assert!(
            look_at < passes_at,
            "the look parenthetical leads the passed-period default: {TASK_BOARD_INSTRUCTIONS}",
        );
    }

    struct SilentSink;
    impl crate::voice::AudioSink for SilentSink {
        fn push(&self, _seat: &SessionSlot, _chunk: forge_tts::Chunk) {}
    }

    struct SilentNotes;
    impl crate::voice::NoteDispatch for SilentNotes {
        fn note(&self, _seat: &SessionSlot, _text: &str) {}
    }

    fn silent_voice() -> Arc<crate::voice::VoiceService> {
        voice_service(true)
    }

    fn voice_service(enabled: bool) -> Arc<crate::voice::VoiceService> {
        Arc::new(crate::voice::VoiceService::new(
            Arc::new(|| Err("no model loads in this test".to_owned())),
            crate::voice::VoiceSettings { enabled, ..crate::voice::VoiceSettings::default() },
            Arc::new(SilentSink),
            Arc::new(SilentNotes),
        ))
    }

    /// Every tool name the catalogue declares to the engine, in sorted order.
    fn declared_names(catalogue: &Catalogue) -> Vec<String> {
        catalogue.declaration().tools.iter().map(|tool| tool.name.clone()).collect()
    }

    /// Every tool name the catalogue declares, in sorted order.
    fn registered_names(kind: SessionKind) -> Vec<String> {
        declared_names(&catalogue(kind))
    }

    /// The text of a reply's single text block.
    fn reply_text(reply: &forge_sdk::host_tools::HostToolReply) -> &str {
        match reply.content.first() {
            Some(forge_sdk::host_tools::HostToolContentBlock::Text { text }) => text,
            other => panic!("expected one text block, got {other:?}"),
        }
    }

    fn agents_tools(kind: SessionKind) -> Vec<String> {
        registered_names(kind).into_iter().filter(|name| name.starts_with("agents__")).collect()
    }

    /// The names the agents family has retired. None may survive: an
    /// alias would leave two names for one verb in the shipped text,
    /// which is the confusion the merge exists to remove.
    ///
    /// Two waves. The eleven `peers__*` / `workers__*` verbs the family
    /// replaced, and the two the family then folded into
    /// `agents__send_message` - a reply is another message, so the split
    /// between them was never a thing a message had to be.
    const OLD_NAMES: [&str; 13] = [
        "peers__whoami",
        "peers__list_agents",
        "peers__tell_agent",
        "peers__ask_agent",
        "workers__spawn",
        "workers__list",
        "workers__capacity",
        "workers__tell",
        "workers__ask",
        "workers__despawn",
        "workers__update",
        "agents__tell",
        "agents__ask",
    ];

    /// Every group that is any-caller BESIDE the browser: both session kinds
    /// manage their own project's reviews, crons, tasks, subscriptions and
    /// decisions. The browser's own names are read off its table instead -
    /// one list per family, so a tool added there cannot leave this behind.
    const ANY_CALLER_TOOLS: [&str; 53] = [
        "review__list",
        "review__get",
        "review__reply",
        "review__resolve",
        "cron__create",
        "cron__list",
        "cron__delete",
        "tasks__create",
        "tasks__update",
        "tasks__list",
        "tasks__delete",
        "gotify__subscribe",
        "gotify__list",
        "gotify__unsubscribe",
        "gotify__apps",
        "gotify__recent",
        "slack__list",
        "slack__subscribe",
        "slack__unsubscribe",
        "slack__post",
        "slack__edit",
        "slack__react",
        "slack__attachment",
        "slack__search",
        "slack__history",
        "slack__replies",
        "slack__user",
        "slack__users",
        "slack__me",
        "slack__pins",
        "slack__bookmarks",
        "settings__index",
        "settings__get",
        "settings__set",
        "settings__unset",
        "systemone__ask_noul",
        "systemone__ask_choice",
        "systemone__ask_score",
        "voice__say",
        "vault__search",
        "vault__get",
        "vault__create",
        "vault__update",
        "vault__trash",
        "vault__restore",
        "vault__fill",
        "vault__attachment_get",
        "vault__attachment_put",
        "vault__folder_list",
        "vault__folder_create",
        "vault__folder_update",
        "vault__folder_delete",
        "vault__batch",
    ];

    #[test]
    fn an_orchestrator_sees_all_eight() {
        assert_eq!(
            agents_tools(SessionKind::Orchestrator),
            [
                "agents__capacity",
                "agents__despawn",
                "agents__handoff",
                "agents__list",
                "agents__send_message",
                "agents__spawn",
                "agents__update",
                "agents__whoami",
            ],
        );
    }

    #[test]
    fn a_thread_sees_only_the_shared_four() {
        // The role gate: a thread gains the cross-project reach the
        // merge adds, and must NOT gain an orchestrator-only verb with it. The
        // handoff is shared because a seat is its own to hand over.
        assert_eq!(
            agents_tools(SessionKind::Thread),
            ["agents__handoff", "agents__list", "agents__send_message", "agents__whoami"],
        );
    }

    #[test]
    fn the_retired_names_are_gone() {
        for kind in [SessionKind::Orchestrator, SessionKind::Thread] {
            let names = registered_names(kind);
            for old in OLD_NAMES {
                assert!(!names.contains(&old.to_owned()), "{old} survives for {kind:?}: {names:?}");
            }
        }
    }

    #[test]
    fn every_any_caller_group_registers_for_both_kinds() {
        let browser: Vec<String> =
            forge_browser::tools::specs::specs().iter().map(|spec| spec.name.to_owned()).collect();
        for kind in [SessionKind::Orchestrator, SessionKind::Thread] {
            let names = registered_names(kind);
            for expected in ANY_CALLER_TOOLS
                .iter()
                .map(|name| (*name).to_owned())
                .chain(browser.iter().cloned())
            {
                assert!(names.contains(&expected), "{expected} must register for {kind:?}");
            }
        }
    }

    /// **The seven small families' advertised contract - names and input
    /// schemas - is byte-identical across their move out of this crate.**
    /// Five of them moved into `forge-tools`, `forge-browser`,
    /// `forge-terminal` and `forge-system-one`; `review` and `voice` stay in
    /// the workspace, so the pin also proves they did not move. A move that
    /// reshapes a tool's name or input schema changes what every session is
    /// told even though no call behaves differently, so the golden holds
    /// exactly that structured contract. Tool prose is guarded by the
    /// per-family token tests, not the golden: a rule-preserving description
    /// reword leaves this pin green. Regenerate the golden only for a
    /// deliberate name or schema change, with `BLESS_SMALL_FAMILIES=1`.
    #[test]
    fn the_small_families_advertise_the_pinned_catalogue() {
        fn is_small_family(name: &str) -> bool {
            ["settings__", "review__", "terminal__", "documents__", "voice__", "systemone__"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                || name.starts_with("browser_")
        }

        let mut surface = serde_json::Map::new();
        for kind in [SessionKind::Orchestrator, SessionKind::Thread] {
            let catalogue = catalogue(kind);
            let declaration = catalogue.declaration();
            let tools: Vec<serde_json::Value> = declaration
                .tools
                .iter()
                .filter(|spec| is_small_family(&spec.name))
                .map(|spec| {
                    serde_json::json!({
                        "name": spec.name,
                        "inputSchema": spec.input_schema.clone(),
                    })
                })
                .collect();
            surface.insert(format!("{kind:?}").to_lowercase(), serde_json::Value::Array(tools));
        }
        // The families are any-caller, so both kinds offer the same surface:
        // the browser's end-host gate is a call refusal, not a registration
        // difference. Compared as rendered bytes, not parsed values, so a
        // serialization-order difference between the kinds cannot pass.
        let rendered = serde_json::to_string_pretty(&surface["orchestrator"]).expect("renders");
        let rendered_thread = serde_json::to_string_pretty(&surface["thread"]).expect("renders");
        assert_eq!(rendered, rendered_thread, "the two kinds render the same catalogue bytes");

        // A dump that read nothing reports the same equality as one that read
        // everything, so the denominator is asserted before the golden.
        let tools = surface["orchestrator"].as_array().expect("a tools array");
        assert_eq!(tools.len(), 53, "the surface dump found {} tools", tools.len());
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/goldens/small_families_tools_list.json");
        if std::env::var_os("BLESS_SMALL_FAMILIES").is_some() {
            std::fs::create_dir_all(path.parent().expect("the golden has a parent"))
                .expect("create the golden dir");
            std::fs::write(&path, format!("{rendered}\n")).expect("write the golden");
        }
        let golden = std::fs::read_to_string(&path).expect("the pinned catalogue reads");
        assert_eq!(
            rendered,
            golden.trim_end(),
            "the small families' advertised names or input schemas changed; if that is intended, \
             regenerate with BLESS_SMALL_FAMILIES=1",
        );
    }

    /// The orchestrator-only task verbs (`tasks__approve` attestation and
    /// `tasks__raise` re-raise doors, #2423/B): a thread is not offered them
    /// at all, and an orchestrator is.
    #[test]
    fn tasks_approve_registers_for_an_orchestrator_only() {
        let orchestrator = registered_names(SessionKind::Orchestrator);
        let thread = registered_names(SessionKind::Thread);
        for verb in ["tasks__approve", "tasks__raise"] {
            assert!(
                orchestrator.contains(&verb.to_owned()),
                "an orchestrator misses {verb}: {orchestrator:?}",
            );
            assert!(
                !thread.contains(&verb.to_owned()),
                "a thread is offered the orchestrator's {verb}: {thread:?}",
            );
        }
    }

    /// The answer door is offered to both kinds: the orchestrator records
    /// any ask in its project and the holding thread records its own row's
    /// answer, while the policy door stays the orchestrator's alone (the
    /// orchestrator-only registration test keeps approve and raise).
    #[test]
    fn tasks_answer_registers_for_both_kinds() {
        let orchestrator = registered_names(SessionKind::Orchestrator);
        let thread = registered_names(SessionKind::Thread);
        for (kind, names) in [("orchestrator", &orchestrator), ("thread", &thread)] {
            assert!(
                names.contains(&"tasks__answer".to_owned()),
                "a {kind} misses tasks__answer: {names:?}",
            );
        }
        assert!(
            !thread.contains(&"tasks__policy".to_owned()),
            "a thread is offered the orchestrator's tasks__policy: {thread:?}",
        );
    }

    /// The two session kinds carry their full catalogue: a thread sees 102
    /// tools and an orchestrator 109 (the four orchestrator-only agents verbs
    /// and the three orchestrator-only tasks verbs on top).
    #[test]
    fn the_two_kinds_carry_their_tool_counts() {
        assert_eq!(
            registered_names(SessionKind::Thread).len(),
            102,
            "a thread's catalogue carries 102 tools",
        );
        assert_eq!(
            registered_names(SessionKind::Orchestrator).len(),
            109,
            "an orchestrator's catalogue carries 109 tools",
        );
    }

    /// Every catalogue declares its tools sorted by name, so the order the
    /// engine receives is deterministic.
    #[test]
    fn tool_names_are_sorted_alphabetically() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            let names = registered_names(kind);
            let mut sorted = names.clone();
            sorted.sort();
            assert_eq!(names, sorted, "the catalogue is sorted for {kind:?}");
        }
    }

    /// One captured tracing record: its level, target and rendered fields.
    #[derive(Clone, Default)]
    struct CaughtLogs(std::sync::Arc<std::sync::Mutex<Vec<(tracing::Level, String, String)>>>);

    struct CaughtFields(String);

    impl tracing::field::Visit for CaughtFields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            let _ = std::fmt::write(&mut self.0, format_args!("{}={value:?}", field.name()));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaughtLogs {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = CaughtFields(String::new());
            event.record(&mut fields);
            self.0.lock().expect("capture").push((
                *event.metadata().level(),
                event.metadata().target().to_owned(),
                fields.0,
            ));
        }
    }

    struct StubProvider {
        spec: HostToolSpec,
        answer: &'static str,
    }

    impl forge_tools::native::host::HostToolProvider for StubProvider {
        fn tools(&self) -> Vec<HostToolSpec> {
            vec![self.spec.clone()]
        }

        fn call<'a>(
            &'a self,
            name: &'a str,
            _input: serde_json::Value,
        ) -> futures::future::BoxFuture<
            'a,
            Option<Result<forge_tools::native::host::HostToolOutput, String>>,
        > {
            let claimed = name == self.spec.name;
            let answer = self.answer;
            Box::pin(async move {
                claimed.then(|| Ok(forge_tools::native::host::HostToolOutput::text(answer)))
            })
        }
    }

    /// The provider's own `deferred` flag is what the declaration carries,
    /// never overwritten by the build, and two providers declaring one tool
    /// name keep the first registered and warn about the repeat.
    #[test]
    fn the_build_keeps_the_providers_deferred_flag_and_the_first_duplicate() {
        let first = StubProvider {
            spec: HostToolSpec {
                name: "tasks__dup".to_owned(),
                description: "first".to_owned(),
                input_schema: serde_json::json!({ "type": "object", "properties": {} }),
                deferred: false,
            },
            answer: "first answer",
        };
        let second = StubProvider {
            spec: HostToolSpec {
                name: "tasks__dup".to_owned(),
                description: "second".to_owned(),
                input_schema: serde_json::json!({ "type": "object", "properties": {} }),
                deferred: true,
            },
            answer: "second answer",
        };
        let caught = CaughtLogs::default();
        let subscriber = tracing_subscriber::registry().with(caught.clone());
        let catalogue = tracing::subscriber::with_default(subscriber, || {
            HostToolSet::new().provider(Arc::new(first)).provider(Arc::new(second)).build()
        });
        let declaration = catalogue.declaration();
        assert_eq!(declaration.tools.len(), 1, "the duplicate name is dropped");
        assert_eq!(declaration.tools[0].name, "tasks__dup");
        assert_eq!(declaration.tools[0].description, "first", "the first provider wins");
        assert!(
            !declaration.tools[0].deferred,
            "the provider's deferred flag is declared as given, not overwritten",
        );
        let logs = caught.0.lock().expect("capture");
        assert!(
            logs.iter().any(|(level, target, fields)| {
                *level == tracing::Level::WARN
                    && target == "forge_workspace::mcp"
                    && fields.contains("duplicate_host_tool_name")
                    && fields.contains("name=tasks__dup")
            }),
            "the collision warns about the dropped duplicate: {logs:?}",
        );
    }

    /// A call for a name two providers declare goes to the declaration's
    /// owner - the first registered provider - not to the second one.
    #[tokio::test]
    async fn the_declarations_owner_answers_a_duplicate_name() {
        let first = StubProvider {
            spec: HostToolSpec {
                name: "tasks__dup".to_owned(),
                description: "first".to_owned(),
                input_schema: serde_json::json!({ "type": "object", "properties": {} }),
                deferred: true,
            },
            answer: "first answer",
        };
        let second = StubProvider {
            spec: HostToolSpec {
                name: "tasks__dup".to_owned(),
                description: "second".to_owned(),
                input_schema: serde_json::json!({ "type": "object", "properties": {} }),
                deferred: true,
            },
            answer: "second answer",
        };
        let catalogue =
            HostToolSet::new().provider(Arc::new(first)).provider(Arc::new(second)).build();
        let reply = HostToolProvider::call(&*catalogue, "tasks__dup", serde_json::json!({})).await;
        assert!(!reply.is_error, "the owning provider answered: {reply:?}");
        assert_eq!(
            reply_text(&reply),
            "first answer",
            "the provider that owns the declaration answers the duplicate name",
        );
    }

    /// The orchestrator-only verbs: a thread lacks the four orchestrator
    /// agents verbs and the three orchestrator tasks verbs; the orchestrator
    /// carries them.
    #[test]
    fn orchestrator_only_verbs_are_offered_to_the_orchestrator_alone() {
        let orchestrator = registered_names(SessionKind::Orchestrator);
        let thread = registered_names(SessionKind::Thread);
        for verb in [
            "agents__capacity",
            "agents__despawn",
            "agents__spawn",
            "agents__update",
            "tasks__approve",
            "tasks__policy",
            "tasks__raise",
        ] {
            assert!(orchestrator.contains(&verb.to_owned()), "an orchestrator misses {verb}");
            assert!(!thread.contains(&verb.to_owned()), "a thread is offered {verb}");
        }
    }

    /// Every declared tool is deferred behind ToolSearch, as the engine
    /// receives it in the declaration.
    #[test]
    fn every_declared_spec_is_deferred() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            let catalogue = catalogue(kind);
            for decl in &catalogue.declaration().tools {
                assert!(decl.deferred, "{} is declared deferred for {kind:?}", decl.name);
            }
        }
    }

    /// The unconfigured systemone family still lists its three tools, and a
    /// call answers the not-configured sentence rather than vanishing.
    #[tokio::test]
    async fn an_unconfigured_systemone_lists_its_tools_and_answers_not_configured() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            let catalogue = catalogue_with(kind, None, None, silent_voice());
            let names = declared_names(&catalogue);
            for name in ["systemone__ask_noul", "systemone__ask_choice", "systemone__ask_score"] {
                assert!(names.contains(&name.to_owned()), "{name} listed for {kind:?}: {names:?}");
            }
            let reply = HostToolProvider::call(
                &*catalogue,
                "systemone__ask_noul",
                serde_json::json!({ "state": "s", "instructions": "q" }),
            )
            .await;
            assert!(reply.is_error, "an unconfigured systemone answers an error: {reply:?}");
            assert!(
                reply_text(&reply).contains("System One is not configured"),
                "the not-configured sentence: {}",
                reply_text(&reply),
            );
        }
    }

    /// The unconfigured vault family still lists its fourteen tools, and a
    /// call answers the not-configured sentence.
    #[tokio::test]
    async fn an_unconfigured_vault_lists_its_tools_and_answers_not_configured() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            let catalogue = catalogue_with(kind, None, None, silent_voice());
            let names = declared_names(&catalogue);
            let vault_tools: Vec<&String> =
                names.iter().filter(|name| name.starts_with("vault__")).collect();
            assert_eq!(vault_tools.len(), 14, "vault lists its fourteen tools for {kind:?}");
            let reply = HostToolProvider::call(
                &*catalogue,
                "vault__search",
                serde_json::json!({ "query": "anything" }),
            )
            .await;
            assert!(reply.is_error, "an unconfigured vault answers an error: {reply:?}");
            assert!(
                reply_text(&reply).contains("the vault is not configured"),
                "the not-configured sentence: {}",
                reply_text(&reply),
            );
        }
    }

    /// A switched-off `[tts]` still lists `voice__say`, and a call answers an
    /// error instead of vanishing.
    #[tokio::test]
    async fn a_disabled_voice_still_lists_say_and_answers_an_error() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            let catalogue = catalogue_with(
                kind,
                Some(MockSystemOneFacade::new().into_arc()),
                None,
                voice_service(false),
            );
            assert!(
                declared_names(&catalogue).contains(&"voice__say".to_owned()),
                "voice__say is listed for {kind:?}",
            );
            let reply = HostToolProvider::call(
                &*catalogue,
                "voice__say",
                serde_json::json!({ "text": "hello" }),
            )
            .await;
            assert!(reply.is_error, "a disabled voice answers an error: {reply:?}");
            assert_eq!(reply_text(&reply), "speech is off");
        }
    }

    /// `browser_end_host` is offered to both kinds; the role gate is in the
    /// call, not in the catalogue.
    #[test]
    fn browser_end_host_is_listed_for_both_kinds() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            assert!(
                registered_names(kind).contains(&"browser_end_host".to_owned()),
                "browser_end_host is offered for {kind:?}",
            );
        }
    }

    /// A name no provider claims answers the catalogue's own refusal.
    #[tokio::test]
    async fn an_unknown_tool_name_answers_no_host_tool_claims() {
        let catalogue = catalogue(SessionKind::Orchestrator);
        for name in ["nobody__owns_this", "no_such_tool"] {
            let reply = HostToolProvider::call(&*catalogue, name, serde_json::json!({})).await;
            assert!(reply.is_error, "{name} answers an error: {reply:?}");
            assert_eq!(reply_text(&reply), format!("no host tool claims `{name}`"));
        }
    }

    /// A `replay-only:` marker exempts the retired tools it NAMES, on one
    /// of the three lines around it.
    ///
    /// Two rules, and each closes a hole the other leaves. Naming: a marker
    /// exempts only the tools written after it, so an unlisted retired name
    /// beside it still fails - a marker naming something absent is merely
    /// inert, and what it cannot do is cover a name it does not list.
    /// Adjacency: the marker must sit on the exempted line, or the line
    /// directly above or below it, so a marker cannot launder a SECOND use
    /// of the same name elsewhere in the same comment block - which is a
    /// stale instruction wearing a replay marker's clothes. Three positions
    /// rather than one because the formatter moves a trailing comment
    /// between an arm's own line and its body, and the two neighbours mean
    /// one marker covers a line either side of it.
    ///
    /// It exists for text that cites a retired name as history: a reader of
    /// what a session recorded before the rename. Nothing can call a retired
    /// tool, so the marker cannot be an alias.
    const REPLAY_ONLY: &str = "replay-only:";

    /// The span of the `OLD_NAMES` declaration itself, which is the only
    /// place a bare quoted retired name is allowed to sit.
    ///
    /// **Scoped to the declaration rather than to a line's shape.** The list
    /// has to name the retired tools in order to assert them away, and a line
    /// that merely LOOKS like an entry is not the list: a retired name
    /// re-registered in a tool list has exactly that shape, and it is the
    /// alias this scan exists to refuse. `None` when the span will
    /// not read, which fails the scan loudly rather than exempting every
    /// entry.
    fn old_names_declaration(text: &str) -> Option<std::ops::RangeInclusive<usize>> {
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.iter().position(|line| line.contains("const OLD_NAMES"))?;
        let end = start + lines[start..].iter().position(|line| line.trim() == "];")?;
        Some(start..=end)
    }

    /// The retired names a marker on, above or below line `at` exempts.
    fn exempted_names(lines: &[&str], at: usize) -> Vec<&'static str> {
        let adjacent = [at.checked_sub(1), Some(at), at.checked_add(1)]
            .into_iter()
            .flatten()
            .filter_map(|i| lines.get(i));
        let mut out = Vec::new();
        for line in adjacent {
            let Some((_, named)) = line.split_once(REPLAY_ONLY) else { continue };
            out.extend(OLD_NAMES.iter().copied().filter(|old| named.contains(old)));
        }
        out
    }

    /// The tracked source files, read from the working tree, paired with how
    /// many were listed.
    ///
    /// Tracked content, not a filesystem walk. A surface forge ships is a
    /// file in the repository, and a walk descends into everything git
    /// excludes - `docs/superpowers/`, `.claude/plans/`, another
    /// worktree's checkout - so it reports a clean tree or a red one
    /// depending on who else is using the machine. The recorded baselines
    /// are `.jsonl`, so the extension filter leaves them out: a capture
    /// holds whatever the capture machine printed.
    ///
    /// **An untracked file is the one blind spot**: `git ls-files` lists
    /// the index, so a source file added but not yet staged is not
    /// scanned. The mirror case - deleted but not staged - fails the
    /// caller's count assertion rather than passing quietly.
    ///
    /// **The client's own files count, and they are the ones this most
    /// rewrote.** A rename that reached `client/src/` and stopped there leaves
    /// the page calling a tool nothing registers, which is the failure the scan
    /// exists to catch - so `.ts` and `.svelte` are in, and the exemption is
    /// line-based like everything else.
    fn tracked_source_files(root: &std::path::Path) -> (usize, Vec<(String, String)>) {
        let listed = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-files", "-z"])
            .output()
            .expect("git ls-files runs");
        assert!(listed.status.success(), "git ls-files failed: {listed:?}");
        let listing = String::from_utf8(listed.stdout).expect("git lists UTF-8 paths");
        let paths: Vec<&str> = listing
            .split('\0')
            .filter(|rel| {
                matches!(
                    std::path::Path::new(rel).extension().and_then(|ext| ext.to_str()),
                    Some("rs" | "md" | "ts" | "svelte")
                )
            })
            .collect();
        let listed_count = paths.len();
        let files = paths
            .into_iter()
            .filter_map(|rel| {
                std::fs::read_to_string(root.join(rel)).ok().map(|text| (rel.to_owned(), text))
            })
            .collect();
        (listed_count, files)
    }

    /// The names are gone rather than aliased, so a session that follows a
    /// stale instruction calls a tool that no longer exists, and nothing
    /// errors until it does.
    #[test]
    fn no_surface_still_names_a_retired_tool() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let (listed, files) = tracked_source_files(&root);
        // Two questions, because a scan that read nothing reports the same
        // clean verdict as a scan that read everything. The count is of
        // files that READ, against what git listed, so a partial failure
        // cannot pass; the second is a floor, so an empty listing cannot.
        assert!(
            !files.is_empty() && files.len() == listed,
            "read {} of {listed} tracked source files, so the scan is not the tree it claims",
            files.len(),
        );
        assert!(
            files.len() > 400,
            "the scan read only {} files, too few for its verdict to mean anything",
            files.len(),
        );
        let mut offenders = Vec::new();
        for (path, text) in files {
            let lines: Vec<&str> = text.lines().collect();
            let declaration = old_names_declaration(&text);
            for (number, line) in lines.iter().enumerate() {
                let exempt = exempted_names(&lines, number);
                let unexempted: Vec<&str> = OLD_NAMES
                    .iter()
                    .copied()
                    .filter(|old| line.contains(old) && !exempt.contains(old))
                    .collect();
                let declared = declaration.as_ref().is_some_and(|span| span.contains(&number));
                if !unexempted.is_empty() && !declared {
                    offenders.push(format!("{path}:{} names {unexempted:?}", number + 1));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "a retired tool name survives at: {offenders:?}. If the line cites one as history \
             rather than calling it, put a `{REPLAY_ONLY}` comment naming that tool on the line \
             itself or the one next to it.",
        );
    }

    /// The exemption has to REJECT, not only accept. Without this the helper
    /// could return every retired name unconditionally - or scan the whole
    /// file rather than the adjacent lines - and the gate would pass while
    /// exempting everything, which is how the pre-rewrite version went wrong
    /// when it skipped the file outright.
    ///
    /// The fixture is built from `OLD_NAMES` rather than repeating the names,
    /// so it cannot drift from what the gate scans for.
    #[test]
    fn the_replay_exemption_names_its_tools_and_only_those() {
        let marker_line = |tool: &str| format!("// {REPLAY_ONLY} {tool}");
        let used_line = |tool: &str| format!("\"mcp__forge__{tool}\",");
        let (wrapped, other) = (OLD_NAMES[9], OLD_NAMES[3]);
        let (mark_wrapped, use_wrapped) = (marker_line(wrapped), used_line(wrapped));
        let (mark_other, use_other) = (marker_line(other), used_line(other));
        let lines = [
            mark_wrapped.as_str(),
            use_wrapped.as_str(),
            "",
            mark_wrapped.as_str(),
            use_other.as_str(),
            "",
            mark_other.as_str(),
            "",
            "",
            use_other.as_str(),
        ];
        assert_eq!(exempted_names(&lines, 1), vec![wrapped], "a marker exempts the tool it names");
        assert!(
            !exempted_names(&lines, 4).contains(&other),
            "a marker naming another tool does not cover this line's tool",
        );
        assert!(
            exempted_names(&lines, 9).is_empty(),
            "a marker three lines away is not adjacent, whatever it names",
        );
        assert!(
            exempted_names(&[use_wrapped.as_str(), "// nothing here"], 0).is_empty(),
            "an unmarked line is exempt from nothing",
        );
    }

    /// **The entry exemption is scoped to the declaration, not to a line's
    /// shape.** A retired name registered as an alias has exactly the shape of
    /// an entry - a bare quoted string on a line of its own - so exempting by
    /// shape is how a re-created alias would pass this scan while being the
    /// thing the scan exists to refuse. The fixture is built from the list
    /// rather than from a literal, which is what keeps this file's own text
    /// from tripping the scan it tests.
    #[test]
    fn a_bare_quoted_name_is_exempt_only_inside_the_declaration() {
        let listing = format!("let tools = [\n    \"{}\",\n];\n", OLD_NAMES[0]);
        assert!(
            old_names_declaration(&listing).is_none(),
            "a text that declares no list exempts nothing at all",
        );

        let source = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mcp.rs"),
        )
        .expect("this file reads");
        let span = old_names_declaration(&source).expect("this file declares OLD_NAMES");
        let lines: Vec<&str> = source.lines().collect();
        assert_eq!(
            lines[span.start() + 1].trim().trim_end_matches(',').trim_matches('"'),
            OLD_NAMES[0],
            "the span opens on the first entry",
        );
        assert!(
            !span.contains(&(span.end() + 1)),
            "and a line past the declaration's close is not exempt",
        );
    }
}
