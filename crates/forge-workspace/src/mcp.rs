//! In-process MCP server forge exposes to every spawned `claude`
//! subprocess.
//!
//! The single MCP server is named `forge` and grouped by submodule. The
//! modules that stay in this crate own the agents core, the task board,
//! Gotify, the caller context, and the review and voice families; the rest
//! live with the integration or leaf that owns them and register here
//! through `forge-mcp`'s [`ToolProvider`](forge_mcp::ToolProvider) seam:
//!
//! - `agents` - every session reaches every other by its slot: `list`,
//!   `send_message`, `whoami` and `handoff` for any caller, plus `spawn`,
//!   `despawn`, `update` and `capacity` for an orchestrator. Tools render as
//!   `mcp__forge__agents__<name>`.
//! - `tasks` - the caller's own project's live task list.
//! - `gotify` - the caller's own Gotify subscriptions.
//! - `review` - the review-conversation loop (list / get / reply / resolve).
//!   Tools render as `mcp__forge__review__<name>`; the family moves to its
//!   own crate when that crate lands.
//! - `voice` - `say`: one utterance spoken aloud to the person listening to
//!   the seat. Renders as `mcp__forge__voice__say`; the family moves to
//!   `forge-voice` when that crate lands.
//! - `browser` (`forge-browser`) - the Playwright tool surface, forwarded to
//!   the server's browser fleet.
//! - `terminal` (`forge-terminal`) - the seat's own PTY, driven by bytes and
//!   keys.
//! - `systemone` (`forge-system-one`) - the decision tools (`ask_noul`,
//!   `ask_choice`, `ask_score`), injected only when `[systemone]` is
//!   configured and enabled.
//! - `documents` (`forge-tools`) - the document hand-off: a session hands
//!   the person at a client a document that opens in the client's own
//!   viewer. Renders as `mcp__forge__documents__hand_off`.
//! - `settings` (`forge-tools`) - forge's own configuration (`index`, `get`,
//!   `set`, `unset`), with every write held for the reader's approval.
//! - `cron` (`forge-tools`) - the caller's own durable crons.
//! - `slack` (`forge-tools`) - the caller's own Slack subscriptions, reads
//!   and held outbound actions.
//! - `vault` (`forge-tools`) - the Vaultwarden family: search, read with a
//!   reveal, create, update, soft-delete and restore items, compute TOTP
//!   codes, move attachments, and manage folders. Every call is held for
//!   the reader's approval. Renders as `mcp__forge__vault__<name>`.
//!
//! Tool surface depends on the calling session's kind:
//!
//! - **Orchestrator** sessions (project orchestrators, including project
//!   sessions another agent spawned) see all eight `agents__*` verbs. An
//!   orchestrator is the only role that can spawn, despawn, update or read
//!   capacity, because each of those acts on the caller's own project.
//! - **Thread** sessions see the four shared verbs and none of the
//!   orchestrator-only ones. The reach is the same: a thread may address any
//!   other session by its slot, its own orchestrator and siblings included. A
//!   handoff is shared because a seat is its own to hand over.
//!
//! Future submodules slot in alongside these (e.g. `worktree`,
//! `memory`) without changing the server name or the auto-approve
//! fast-path in `forge-sdk::control_dispatch` (which matches the
//! `mcp__forge__` prefix at the tool-name level).

use std::collections::BTreeSet;
use std::sync::Arc;

use forge_sdk::mcp::server::{McpServer, McpServerBuilder};

use forge_browser::tools::facade::BrowserFacade;
use forge_system_one::tools::facade::SystemOneFacade;
use forge_terminal::tools::facade::TerminalFacade;
use forge_tools::documents::facade::DocumentFacade;
use forge_tools::settings::facade::SettingsFacade;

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

/// The toggleable MCP families. `agents` is always on and is not here:
/// a thread without `tell`/`ask` cannot report to its orchestrator. `review` is
/// always on too, but it is here because a selection may still name it
/// (old calls and stored rows do) - listing it is redundant, not refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum McpFamily {
    Review,
    Cron,
    Tasks,
    Gotify,
    Slack,
    Systemone,
    Voice,
    Vault,
}

impl McpFamily {
    /// Every toggleable family, in wire order.
    pub const ALL: [McpFamily; 8] = [
        McpFamily::Review,
        McpFamily::Cron,
        McpFamily::Tasks,
        McpFamily::Gotify,
        McpFamily::Slack,
        McpFamily::Systemone,
        McpFamily::Voice,
        McpFamily::Vault,
    ];

    /// The default set: a thread whose row names none gets everything.
    pub fn all() -> BTreeSet<McpFamily> {
        Self::ALL.into_iter().collect()
    }

    /// The wire spelling, also the family segment its tool names carry.
    pub fn as_str(self) -> &'static str {
        match self {
            McpFamily::Review => "review",
            McpFamily::Cron => "cron",
            McpFamily::Tasks => "tasks",
            McpFamily::Gotify => "gotify",
            McpFamily::Slack => "slack",
            McpFamily::Systemone => "systemone",
            McpFamily::Voice => "voice",
            McpFamily::Vault => "vault",
        }
    }

    /// Parse a spawn argument's spelling; `None` for anything else.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|family| family.as_str() == name)
    }
}

/// A stored selection's resolved set: absent or empty means every
/// family; names are canonicalised into wire order and de-duplicated.
/// Unknown names cannot be written by either tool (both validate), but a
/// hand-edited row could carry one - it is dropped loudly rather than
/// widening or narrowing the surface silently.
///
/// `review` is always on for every thread and is inserted into whatever
/// the row selects, so a review on the thread's own branch is answered by
/// the thread that did the work. Both consumers - the server build and
/// the prompt composer - read this set, so the rule lives here once.
/// Listing `review` stays accepted (old calls and stored rows carry it)
/// and is simply redundant.
pub(crate) fn resolve_mcp_families(stored: Option<&[String]>) -> BTreeSet<McpFamily> {
    let Some(stored) = stored else {
        return McpFamily::all();
    };
    if stored.is_empty() {
        return McpFamily::all();
    }
    let mut requested: BTreeSet<McpFamily> = stored
        .iter()
        .filter_map(|name| {
            let parsed = McpFamily::parse(name);
            if parsed.is_none() {
                tracing::warn!(
                    target: "forge_workspace::mcp",
                    event_name = "unknown_mcp_family_in_row",
                    name = %name,
                    "a stored mcp family name is not selectable; ignoring it",
                );
            }
            parsed
        })
        .collect();
    if requested.is_empty() {
        // A row nothing valid survives from is corrupt, not a selection
        // of nothing: fail open to every family the way an unreadable
        // row does, never to agents-only beside a withheld line per family.
        tracing::warn!(
            target: "forge_workspace::mcp",
            event_name = "mcp_family_row_all_unknown",
            "every stored mcp family name was unselectable; reading the row as every family",
        );
        return McpFamily::all();
    }
    requested.insert(McpFamily::Review);
    requested
}

/// The effective set: the stored selection resolved, then narrowed by
/// what this forge's config can actually inject - the same gates the
/// build applies, so the prompt's withheld lines cannot drift from the
/// tools the session really gets. `[systemone]` and `[tts]` off are the
/// config gates that remove a family outright. `review` has no gate: it
/// is always on for every thread, so no config and no stored selection
/// can remove it.
pub(crate) fn effective_mcp_families(
    stored: Option<&[String]>,
    systemone_available: bool,
    voice_available: bool,
    vault_available: bool,
) -> BTreeSet<McpFamily> {
    let mut families = resolve_mcp_families(stored);
    if !systemone_available {
        families.remove(&McpFamily::Systemone);
    }
    if !voice_available {
        families.remove(&McpFamily::Voice);
    }
    if !vault_available {
        families.remove(&McpFamily::Vault);
    }
    families
}

/// The canonical stored form of a selection: names in wire order,
/// de-duplicated; an empty list means every family, so it is stored as
/// `None`.
pub(crate) fn canonical_mcp_families(names: &[String]) -> Result<Option<Vec<String>>, String> {
    if names.is_empty() {
        return Ok(None);
    }
    let mut selected: BTreeSet<McpFamily> = BTreeSet::new();
    for name in names {
        if name == "agents" {
            return Err("`agents` is always on for every thread and cannot be listed".to_owned());
        }
        // The browser is the other always-on group, for a different reason:
        // it is one machine-global client rather than a project's scope, so
        // there is nothing a project could withhold.
        if name == "browser" {
            return Err("`browser` is always on for every session and cannot be listed".to_owned());
        }
        let Some(family) = McpFamily::parse(name) else {
            let selectable: Vec<&str> =
                McpFamily::ALL.iter().map(|family| family.as_str()).collect();
            return Err(format!(
                "unknown MCP family `{name}`; the selectable families are: {}",
                selectable.join(", ")
            ));
        };
        selected.insert(family);
    }
    Ok(Some(selected.into_iter().map(McpFamily::as_str).map(str::to_owned).collect()))
}

/// The lines a thread's prompt carries for the families it was NOT
/// given: one per withheld family, in wire order. All families selected
/// means no lines. This wording ships as the thread's own instruction
/// (rule 17), so it says what is absent and what to do instead.
pub(crate) fn withheld_family_lines(families: &BTreeSet<McpFamily>) -> Vec<&'static str> {
    McpFamily::ALL
        .into_iter()
        .filter(|family| !families.contains(family))
        .map(|family| match family {
            // No set the spawn paths build omits review - the resolver
            // always inserts it - so this arm cannot ship. It stays so the
            // match is exhaustive over the enum.
            McpFamily::Review => {
                "This session has no `review__*` tools. Review threads for your work are \
                 handled through your orchestrator - ask it to relay findings or to post your replies."
            }
            McpFamily::Cron => {
                "This session has no `cron__*` tools. You cannot schedule durable work; ask \
                 your orchestrator to set up any recurring task."
            }
            McpFamily::Tasks => {
                "This session has no `tasks__*` tools. The project task list is not yours to \
                 edit; report status to your orchestrator instead."
            }
            McpFamily::Gotify => {
                "This session has no `gotify__*` tools. Notifications from Gotify do not \
                 reach you; your orchestrator carries anything urgent."
            }
            McpFamily::Slack => {
                "This session has no `slack__*` tools. Channel reads and posts go through \
                 your orchestrator."
            }
            McpFamily::Systemone => {
                "This session has no `systemone__*` decision tools. When a decision is \
                 material and not obvious, route it to your orchestrator instead of guessing."
            }
            McpFamily::Voice => {
                "This session has no `voice__*` tools. The person listening cannot hear this \
                 session; put anything they should know in your message to your orchestrator."
            }
            McpFamily::Vault => {
                "This session has no `vault__*` tools. Credentials in the vault are not \
                 reachable from this session; ask your orchestrator to read or change them."
            }
        })
        .collect()
}

/// The facades one session's server is composed from: the agents pair
/// plus one per toggleable family.
pub struct ForgeServerFacades {
    pub workspace: Arc<dyn WorkspaceFacade>,
    pub threads: Arc<dyn ThreadFacade>,
    pub browser: Arc<dyn BrowserFacade>,
    pub terminal: Arc<dyn TerminalFacade>,
    pub documents: Arc<dyn DocumentFacade>,
    pub review: Arc<dyn ReviewFacade>,
    /// The cron family's tools. The family owns its provider; the host
    /// registers it whenever the family is selected, and every composition
    /// supplies one - there is no disabled-cron shape to fall through.
    pub cron: Arc<dyn forge_mcp::ToolProvider>,
    pub gotify: Arc<dyn GotifyFacade>,
    /// The Slack family's tools. The family owns its provider; the host
    /// registers it. Present whenever the family is selected: a file with no
    /// `[[slack]]` entry still advertises the tools, which answer the
    /// refusal themselves.
    pub slack: Option<Arc<dyn forge_mcp::ToolProvider>>,
    pub settings: Arc<dyn SettingsFacade>,
    pub tasks: Arc<dyn TasksFacade>,
    pub systemone: Option<Arc<dyn SystemOneFacade>>,
    pub voice: Arc<crate::voice::VoiceService>,
    /// The vault family's tools, `None` when `[vault]` is absent. The tools
    /// are doubly gated like systemone's: the family must be selected and a
    /// session must exist. The family owns its provider; the host registers it.
    pub vault: Option<Arc<dyn forge_mcp::ToolProvider>>,
}

/// Build the per-session `forge` MCP server. ONE McpServer named
/// `forge` carrying the coordination tool groups appropriate for the
/// calling session's [`SessionKind`]:
///
/// - [`SessionKind::Orchestrator`] → agents (all eight) + the selected families.
/// - [`SessionKind::Thread`] → agents (the shared four) + the selected
///   families.
///
/// `families` narrows the toggleable groups: only the selected ones
/// register. The `agents` core is unconditional, and `systemone` is
/// doubly gated - the family and a configured client.
///
/// `review`, `cron`, `tasks`, `gotify` and `slack` are any-caller, so they
/// register for both kinds - unlike the four orchestrator-only `agents__*` verbs. What
/// each acts on is scoped rather than gated on session kind: a review
/// conversation belongs to a project and branch, crons and subscriptions to
/// the caller that made them, and tasks to the caller's project. A review
/// nudge lands on a thread seat, so the family is always on for threads:
/// the thread that did the work can always answer a review on its branch.
///
/// All submodules share the server name so the LLM sees a single
/// namespace (`mcp__forge__<group>__*`) and the auto-approve fast-path
/// in `forge-sdk::control_dispatch` matches every tool group with one
/// `mcp__forge__` prefix check.
///
/// Building two separate `McpServer::builder("forge")` instances and
/// pushing both into `OptionsBuilder::mcp_server` would collide on
/// the duplicate name and the CLI would reject one - so the right
/// shape is to combine the (selected) tool sets into a single
/// builder here.
///
/// `slot` is the calling session's slot. Each tool holds its own clone
/// of it, which is safe because a slot is stable across `/new` and
/// `/resume` - those swap the occupant and leave the slot alone.
pub fn build_forge_server(
    facades: ForgeServerFacades,
    families: &BTreeSet<McpFamily>,
    slot: &SessionSlot,
    kind: SessionKind,
) -> McpServer {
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
    let mut builder = McpServerBuilder::new("forge", env!("CARGO_PKG_VERSION"));
    let dispatcher = Arc::new(AgentDispatcher::new(workspace, threads.clone()));
    builder = agents::add_shared_tools(builder, dispatcher, slot.clone());
    if matches!(kind, SessionKind::Orchestrator) {
        builder = agents::add_orchestrator_tools(builder, threads, slot.clone());
    }
    // Unconditional for both kinds: the browser is the SERVER's fleet rather
    // than a per-project scope, so every session may drive it, and a server
    // with no host answers with its own sentence rather than a tool that
    // varies by who is running. The one exception is `browser_end_host`: every
    // session is offered it, and only an orchestrator may use it, because it ends a
    // host every session on the profile shares.
    builder =
        builder.provider(Arc::new(forge_browser::tools::BrowserTools::new(browser, slot.clone())));
    // Unconditional for the same reason: the terminal is one per seat on the
    // machine, not a per-project scope, and it carries no approval gate -
    // Bash through the CLI already reaches the shell here.
    builder = builder
        .provider(Arc::new(forge_terminal::tools::TerminalTools::new(terminal, slot.clone())));
    // Unconditional for the same reason: a hand-off reads the caller's own
    // tree, so every session may hand a document and no project has anything
    // to withhold. The tool still takes the caller's review family, because a
    // session without it can hand a document off but cannot read the review
    // back, so its answer says so.
    let review_available = families.contains(&McpFamily::Review);
    builder = builder.provider(Arc::new(forge_tools::documents::DocumentTools::new(
        documents,
        slot.clone(),
        review_available,
    )));
    // Unconditional for the same reason: the config is every session's own
    // environment, so no project has anything to withhold and every write is
    // held for the reader regardless.
    builder = builder
        .provider(Arc::new(forge_tools::settings::SettingsTools::new(settings, slot.clone())));
    if review_available {
        builder = review::add_tools(builder, review, slot.clone());
    }
    // The family owns its provider; the host only registers it.
    if families.contains(&McpFamily::Cron) {
        builder = builder.provider(cron);
    }
    if families.contains(&McpFamily::Gotify) {
        builder = gotify::add_tools(builder, gotify, slot.clone());
    }
    if families.contains(&McpFamily::Tasks) {
        builder = tasks::add_tools(
            builder,
            tasks,
            slot.clone(),
            matches!(kind, SessionKind::Orchestrator),
        );
    }
    // Doubly gated: the family is selected AND a client exists - a
    // disabled `[systemone]` leaves no tool a session could try.
    if families.contains(&McpFamily::Systemone)
        && let Some(systemone) = systemone
    {
        builder =
            builder.provider(Arc::new(forge_system_one::tools::SystemOneTools::new(systemone)));
    }
    // The family owns its provider; the host only registers it.
    if families.contains(&McpFamily::Slack)
        && let Some(slack) = slack
    {
        builder = builder.provider(slack);
    }
    // Doubly gated like `systemone`: a switched-off `[tts]` leaves no tool a
    // session could try, even when the family is selected.
    if families.contains(&McpFamily::Voice) && voice.enabled() {
        builder = voice::add_tools(builder, voice, slot.clone());
    }
    // Doubly gated like `systemone`: an absent `[vault]` leaves no tool a
    // session could try, even when the family is selected.
    if families.contains(&McpFamily::Vault)
        && let Some(vault) = vault
    {
        builder = builder.provider(vault);
    }
    builder.instructions(TASK_BOARD_INSTRUCTIONS).build()
}

/// What every session is told about the board at session start, through
/// the protocol's `instructions` field - the channel that reaches the
/// model without a tool call. Claude Code truncates it at 2048
/// characters, so the critical half leads; the shipped-text gate (rule
/// 17) covers the wording.
pub(crate) const TASK_BOARD_INSTRUCTIONS: &str = "\
The board is for running work: a landed row with no children and no epic above it is \
deleted, never left completed; a landed child of an epic - open or already terminal - is \
completed and left terminal so the epic can read `to close` (a verify=user child waits). \
Claim an unassigned row; one in progress per thread. tasks__update each change; attach the PR. \
tasks__wait `kind`: user (a question for the user, minted only by the orchestrator: a hold \
they asked for, something ambiguous after the decision model, peers and your own review, or a \
review they should give when they return), dependency (other tasks - ids in `on`), resource \
(account/CI/machine), or orchestrator (a thread's block, or a hand-over wait held to the cut's \
merge or close); a user ask's `ask` is decision, clarification, exception or teaching. \
Acknowledge and snooze are the person's acts: no tool writes them. An orchestrator who can \
continue but wants the person's review raises the same wait - prose is not a surface; the \
orchestrator puts every ask on the person (manual steps too) on a board row; re-surface with \
`tasks__raise`, never report-line prose; when a deadline default (escalate or reask) ran or \
an ack was forgotten, ask directly with `AskUserQuestion`; record `tasks__answer` an ask, \
`tasks__approve` a look; send-back: `tasks__update` detail+in_progress, \
`agents__send_message` the owner. **Urgency**: mint `tasks__wait` first for every ask; a \
needed-now ask goes directly (record `tasks__answer`); others wait - blocked, not \
annotated. Findings: tasks__create, except a defect in the cut's own scope (its thread fixes it); \
other defects file as issues; nothing else is deferred. A verify=user row's completion waits \
on the user's look: completing it parks it; a move into waiting mints the same park; record \
the quoted look with tasks__approve (never a decision); minted on the row, never inherited \
from an epic (whose gate is its own); completing the ROOT row of an epic closes it and \
archives the tree. Chase an over-estimate once; answer with an update.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::gotify::facade::MockGotifyFacade;
    use crate::mcp::peers::facade::MockWorkspaceFacade;
    use crate::mcp::review::facade::MockReviewFacade;
    use crate::mcp::tasks::facade::MockTasksFacade;
    use crate::mcp::threads::facade::MockThreadFacade;
    use forge_browser::tools::facade::MockBrowserFacade;
    use forge_system_one::tools::facade::MockSystemOneFacade;
    use forge_tools::cron::facade::MockCronFacade;
    use forge_tools::documents::facade::MockDocumentFacade;
    use forge_tools::settings::facade::MockSettingsFacade;
    use forge_tools::slack::SlackTools;
    use forge_tools::slack::facade::MockSlackFacade;

    fn fake_key(s: &str) -> SessionSlot {
        SessionSlot::from_str_for_test(s)
    }

    /// The configured shape: a systemone client exists, so its any-caller
    /// tools register for both kinds.
    fn forge_server(kind: SessionKind) -> McpServer {
        forge_server_with(kind, Some(MockSystemOneFacade::new().into_arc()))
    }

    fn forge_server_with(
        kind: SessionKind,
        systemone_facade: Option<Arc<dyn SystemOneFacade>>,
    ) -> McpServer {
        forge_server_families(kind, &McpFamily::all(), systemone_facade)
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

    /// The built server hands the contract to every session: the constant
    /// reaches the real initialize result, not just the source.
    #[tokio::test]
    async fn the_built_server_carries_the_task_instructions() {
        let server = forge_server(SessionKind::Orchestrator);
        let request: forge_sdk::mcp::protocol::JsonRpcRequest =
            serde_json::from_value(serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" },
            }))
            .expect("an initialize request");
        let response = server.dispatch(&request).await.expect("an id-bearing request is answered");
        let result = serde_json::to_value(response.result.expect("initialize succeeds"))
            .expect("serializes");
        assert_eq!(
            result["instructions"], TASK_BOARD_INSTRUCTIONS,
            "the built server's initialize carries the board's contract",
        );
    }

    /// **The served catalogue carries the completion claim (#3194).** A
    /// session can only state `evidence` if the `tools/list` it receives
    /// offers the field, so what the spawn's own builder serves is pinned
    /// here for both write tools and both session kinds: the description
    /// prose naming `evidence` while the schema omits it would leave every
    /// completion refused with nowhere to put the claim.
    #[tokio::test]
    async fn the_served_catalogue_offers_evidence_on_both_task_write_tools() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            let server = forge_server(kind);
            let request: forge_sdk::mcp::protocol::JsonRpcRequest =
                serde_json::from_value(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/list",
                }))
                .expect("a tools/list request");
            let response =
                server.dispatch(&request).await.expect("an id-bearing request is answered");
            let result = serde_json::to_value(response.result.expect("tools/list succeeds"))
                .expect("serializes");
            for name in ["tasks__update", "tasks__create"] {
                let entry = result["tools"]
                    .as_array()
                    .expect("a tools array")
                    .iter()
                    .find(|entry| entry["name"] == name)
                    .unwrap_or_else(|| panic!("{name} is served for {kind:?}"));
                let properties = &entry["inputSchema"]["properties"];
                let evidence = properties
                    .get("evidence")
                    .unwrap_or_else(|| panic!("{name} serves `evidence` for {kind:?}: {entry}"));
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
    #[tokio::test]
    async fn the_served_catalogue_offers_every_tasks_wait_field() {
        for kind in [SessionKind::Thread, SessionKind::Orchestrator] {
            let server = forge_server(kind);
            let request: forge_sdk::mcp::protocol::JsonRpcRequest =
                serde_json::from_value(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/list",
                }))
                .expect("a tools/list request");
            let response =
                server.dispatch(&request).await.expect("an id-bearing request is answered");
            let result = serde_json::to_value(response.result.expect("tools/list succeeds"))
                .expect("serializes");
            let entry = result["tools"]
                .as_array()
                .expect("a tools array")
                .iter()
                .find(|entry| entry["name"] == "tasks__wait")
                .unwrap_or_else(|| panic!("tasks__wait is served for {kind:?}"));
            let properties = &entry["inputSchema"]["properties"];
            for field in [
                "id", "kind", "detail", "on", "ask", "question", "options", "class", "due",
                "default", "version",
            ] {
                assert!(
                    properties.get(field).is_some(),
                    "tasks__wait serves `{field}` for {kind:?}: {entry}",
                );
            }
            assert_eq!(
                entry["inputSchema"]["required"],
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

    /// The board contract is where a session first learns that
    /// `kind: user` routes to the person, so the test for parking there
    /// rides the same line: without it the contract teaches the route and
    /// leaves out when taking it is right.
    #[test]
    fn the_task_instructions_carry_the_attention_rule() {
        assert!(
            TASK_BOARD_INSTRUCTIONS.contains(
                "a hold they asked for, something ambiguous after the decision model, peers and \
                 your own review, or a review they should give when they return"
            ),
            "the parking test rides the kind: user clause, channels and bar together",
        );
        assert!(
            TASK_BOARD_INSTRUCTIONS
                .contains("user (a question for the user, minted only by the orchestrator"),
            "the user wait is the orchestrator's to mint: {TASK_BOARD_INSTRUCTIONS}",
        );
        assert!(
            TASK_BOARD_INSTRUCTIONS.contains(
                "An orchestrator who can continue but wants the person's review raises the same wait - \
                 prose is not a surface"
            ),
            "the at-convenience channel rides the same rule: {TASK_BOARD_INSTRUCTIONS}",
        );
        assert!(
            TASK_BOARD_INSTRUCTIONS.contains(
                "orchestrator (a thread's block, or a hand-over wait held \
                 to the cut's merge or close)"
            ),
            "the wait-kind list names every kind, the hand-over wait included: \
             {TASK_BOARD_INSTRUCTIONS}",
        );
        for clause in [
            "the orchestrator puts every ask on the person (manual steps too) on a board row",
            "re-surface with `tasks__raise`, never report-line prose",
            "when a deadline default (escalate or reask) ran or an ack was forgotten, ask \
             directly with `AskUserQuestion`",
            "record `tasks__answer` an ask, `tasks__approve` a look; send-back: \
             `tasks__update` detail+in_progress, `agents__send_message` the owner",
            "**Urgency**: mint `tasks__wait` first for every ask; a needed-now ask goes \
             directly (record `tasks__answer`); others wait - blocked, not annotated",
        ] {
            assert!(
                TASK_BOARD_INSTRUCTIONS.contains(clause),
                "the board contract drops '{clause}': {TASK_BOARD_INSTRUCTIONS}",
            );
        }
    }

    /// The look's sequence is in the always-on block (#3260 review): a
    /// session that reads only the session-start instructions learns that
    /// a verify=user row reaches the look by completing it (the gate
    /// parks it) or by a move into waiting (which mints the same park),
    /// and that tasks__approve records the quote.
    #[test]
    fn the_task_instructions_name_the_look_sequence() {
        for clause in [
            "A verify=user row's completion waits on the user's look",
            "completing it parks it; a move into waiting mints the same park",
            "record the quoted look with tasks__approve",
        ] {
            assert!(
                TASK_BOARD_INSTRUCTIONS.contains(clause),
                "the instructions do not name the look sequence ({clause}): \
                 {TASK_BOARD_INSTRUCTIONS}",
            );
        }
    }

    /// The person's own acts stay the person's: a session that read only
    /// this block would otherwise reach for an ack or a snooze it has no
    /// verb for, and a teaching's policy note would be a thing nobody knew
    /// the board kept.
    #[test]
    fn the_task_instructions_keep_acknowledge_and_snooze_the_persons() {
        assert!(
            TASK_BOARD_INSTRUCTIONS
                .contains("Acknowledge and snooze are the person's acts: no tool writes them"),
            "the ack and snooze rule is not in the always-on block: {TASK_BOARD_INSTRUCTIONS}",
        );
        assert!(
            TASK_BOARD_INSTRUCTIONS
                .contains("a user ask's `ask` is decision, clarification, exception or teaching"),
            "the four ask kinds are not named: {TASK_BOARD_INSTRUCTIONS}",
        );
    }

    /// A finding of a cut under review goes to its authoring thread, not
    /// the board: the instructions every session reads are where the
    /// filing habit was taught, so they carry the carve-out too.
    #[test]
    fn the_task_instructions_send_a_cuts_finding_to_its_author() {
        assert!(
            TASK_BOARD_INSTRUCTIONS.contains(
                "except a defect in the cut's own scope (its thread fixes it); \
                 other defects file as issues"
            ),
            "the filing clause carries the authoring-thread carve-out: {TASK_BOARD_INSTRUCTIONS}",
        );
        assert!(
            TASK_BOARD_INSTRUCTIONS.contains("nothing else is deferred"),
            "the deferral ban still covers everything outside the cut",
        );
    }

    /// The board's shape is stated before any tool call (#2377): the
    /// board is for running work, so a landed row with no children and no
    /// epic above it is deleted in the same pass - the discipline the
    /// instructions owe a session that reads no description. The claim is
    /// the discipline rather than a filter: the drawn board keeps its
    /// terminal lanes, so "shows only running rows" would be false of the
    /// surface a caller is about to read. The epic carve-out rides here
    /// too, since the instructions are all some sessions read.
    #[test]
    fn the_task_instructions_name_the_board_shape() {
        assert!(
            TASK_BOARD_INSTRUCTIONS.starts_with("The board is for running work:"),
            "the instructions open by naming the board, so no sentence hangs on an antecedent \
             the trim dropped: {TASK_BOARD_INSTRUCTIONS}",
        );
        assert!(
            TASK_BOARD_INSTRUCTIONS.contains(
                "The board is for running work: a landed row with no children and no epic above it \
                 is deleted, never left completed; a landed child of an epic - open or already \
                 terminal - is completed and left terminal so the epic can read `to close` (a \
                 verify=user child waits)"
            ),
            "the instructions name the board's shape: {TASK_BOARD_INSTRUCTIONS}",
        );
        // The archive case rides the shape too (#2377): a later edit
        // dropping "completing the ROOT row ... archives the tree" would
        // leave the carve-out pointing at a close signal nothing acts on.
        assert!(
            TASK_BOARD_INSTRUCTIONS
                .contains("completing the ROOT row of an epic closes it and archives the tree"),
            "the instructions state the archive that closes an epic: {TASK_BOARD_INSTRUCTIONS}",
        );
    }

    /// The user gate is minted on the row and never inherited from its
    /// epic (#2423): the always-on block states it, so no session reads
    /// an epic's gate as its children's and parks a completed child on a
    /// look nobody owes.
    #[test]
    fn the_task_instructions_state_the_minted_gate() {
        assert!(
            TASK_BOARD_INSTRUCTIONS.contains(
                "minted on the row, never inherited from an epic (whose gate is its own)"
            ),
            "the instructions state where the gate lives: {TASK_BOARD_INSTRUCTIONS}",
        );
    }

    /// The claim is scoped to unassigned rows (#2416): an orchestrator assigns a
    /// thread's row at creation, and a thread reading only this block
    /// would otherwise claim another row than the one it was given.
    #[test]
    fn the_task_instructions_claim_only_an_unassigned_row() {
        assert!(
            TASK_BOARD_INSTRUCTIONS.contains("Claim an unassigned row; one in progress per thread"),
            "the instructions scope the claim: {TASK_BOARD_INSTRUCTIONS}",
        );
    }

    /// A dependency wait names a blocker set whose ids go in `on`: the
    /// always-on block states the plural shape the schema requires.
    #[test]
    fn the_task_instructions_state_multi_blocker_dependency_waits() {
        assert!(
            TASK_BOARD_INSTRUCTIONS.contains("dependency (other tasks - ids in `on`)"),
            "the instructions state the blocker-set shape: {TASK_BOARD_INSTRUCTIONS}",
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
        Arc::new(crate::voice::VoiceService::new(
            Arc::new(|| Err("no model loads in this test".to_owned())),
            crate::voice::VoiceSettings::default(),
            Arc::new(SilentSink),
            Arc::new(SilentNotes),
        ))
    }

    fn forge_server_families(
        kind: SessionKind,
        families: &std::collections::BTreeSet<McpFamily>,
        systemone_facade: Option<Arc<dyn SystemOneFacade>>,
    ) -> McpServer {
        forge_server_families_with(kind, families, systemone_facade, true)
    }

    fn forge_server_families_with(
        kind: SessionKind,
        families: &std::collections::BTreeSet<McpFamily>,
        systemone_facade: Option<Arc<dyn SystemOneFacade>>,
        vault_configured: bool,
    ) -> McpServer {
        let vault = vault_configured.then(|| {
            Arc::new(forge_tools::vault::VaultTools::new(
                forge_tools::vault::MockVaultFacade::new().into_arc(),
                fake_key("test"),
            )) as Arc<dyn forge_mcp::ToolProvider>
        });
        build_forge_server(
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
                slack: Some(Arc::new(SlackTools::new(
                    MockSlackFacade::new().into_arc(),
                    SessionSlot::from_str_for_test("caller"),
                ))),

                settings: MockSettingsFacade::new().into_arc(),
                tasks: MockTasksFacade::new().into_arc(),
                systemone: systemone_facade,
                voice: silent_voice(),
                vault,
            },
            families,
            &fake_key("test"),
            kind,
        )
    }

    /// **A switched-off `[vault]` leaves no vault tool.** The family may be
    /// selected, but with no session behind it the family registers nothing;
    /// a tool a session could try would tell the model credentials are
    /// reachable when they are not.
    #[test]
    fn an_absent_vault_configuration_registers_no_vault_tools() {
        let server = forge_server_families_with(
            SessionKind::Orchestrator,
            &McpFamily::all(),
            Some(MockSystemOneFacade::new().into_arc()),
            false,
        );
        let names = names_of(&server);
        assert!(
            !names.iter().any(|name| name.starts_with("vault__")),
            "no vault tool registers without a configured session: {names:?}",
        );
        let configured = names_of(&forge_server(SessionKind::Orchestrator));
        assert!(
            configured.iter().any(|name| name.starts_with("vault__")),
            "the control: the same build with [vault] configured does register them",
        );
    }

    /// Every tool name the server registered, read off its debug
    /// listing - which is exactly the set the LLM is offered.
    fn registered_names(kind: SessionKind) -> Vec<String> {
        names_of(&forge_server(kind))
    }

    fn names_of(server: &McpServer) -> Vec<String> {
        let debug = format!("{server:?}");
        let (_, tools) = debug.split_once("tools: [").expect("debug lists the tool names");
        let (tools, _) = tools.split_once(']').expect("the tool list is closed");
        tools
            .split(", ")
            .map(|name| name.trim_matches('"').to_owned())
            .filter(|name| !name.is_empty())
            .collect()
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
    #[tokio::test]
    async fn the_small_families_advertise_the_pinned_catalogue() {
        fn is_small_family(name: &str) -> bool {
            ["settings__", "review__", "terminal__", "documents__", "voice__", "systemone__"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                || name.starts_with("browser_")
        }

        let mut surface = serde_json::Map::new();
        for kind in [SessionKind::Orchestrator, SessionKind::Thread] {
            let server = forge_server_families(
                kind,
                &McpFamily::all(),
                Some(MockSystemOneFacade::new().into_arc()),
            );
            let request: forge_sdk::mcp::protocol::JsonRpcRequest = serde_json::from_value(
                serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            )
            .expect("a tools/list request");
            let response =
                server.dispatch(&request).await.expect("an id-bearing request is answered");
            let result = serde_json::to_value(response.result.expect("tools/list succeeds"))
                .expect("serializes");
            let mut tools: Vec<serde_json::Value> = result["tools"]
                .as_array()
                .expect("a tools array")
                .iter()
                .filter(|entry| entry["name"].as_str().is_some_and(is_small_family))
                .cloned()
                .map(|mut entry| {
                    if let Some(object) = entry.as_object_mut() {
                        let _ = object.remove("description");
                    }
                    entry
                })
                .collect();
            tools.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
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

    /// The orchestrator's attestation door is orchestrator-only (#2423/B): a thread is not
    /// offered the verb at all, and an orchestrator is.
    #[test]
    fn tasks_approve_registers_for_an_orchestrator_only() {
        let orchestrator = registered_names(SessionKind::Orchestrator);
        let thread = registered_names(SessionKind::Thread);
        assert!(
            orchestrator.contains(&"tasks__approve".to_owned()),
            "an orchestrator misses the door: {orchestrator:?}"
        );
        assert!(
            !thread.contains(&"tasks__approve".to_owned()),
            "a thread is offered the orchestrator's door: {thread:?}",
        );
    }

    /// The orchestrator's re-raise door is orchestrator-only: a thread is not
    /// offered the verb at all, and an orchestrator is.
    #[test]
    fn tasks_raise_registers_for_an_orchestrator_only() {
        let orchestrator = registered_names(SessionKind::Orchestrator);
        let thread = registered_names(SessionKind::Thread);
        assert!(
            orchestrator.contains(&"tasks__raise".to_owned()),
            "an orchestrator misses the door: {orchestrator:?}"
        );
        assert!(
            !thread.contains(&"tasks__raise".to_owned()),
            "a thread is offered the orchestrator's door: {thread:?}",
        );
    }

    /// The injection gate: without a configured `[systemone]` the decision
    /// tools must not appear at all - a session cannot try what forge
    /// chose not to offer.
    #[test]
    fn systemone_tools_absent_without_a_client() {
        for kind in [SessionKind::Orchestrator, SessionKind::Thread] {
            let names = names_of(&forge_server_with(kind, None));
            for absent in ["systemone__ask_noul", "systemone__ask_choice", "systemone__ask_score"] {
                assert!(
                    !names.contains(&absent.to_owned()),
                    "{absent} must be absent without a client for {kind:?}: {names:?}"
                );
            }
        }
    }

    /// Withhold every toggleable family and only the always-on cores
    /// survive: the four shared verbs plus the browser surface for a
    /// thread, all eight for an orchestrator.
    ///
    /// **The browser tools are here rather than in a family, and that is the
    /// rule this test now pins**: they register for a session whose every
    /// toggleable family was withheld, because the browser is one
    /// machine-global client rather than a scope a project can be denied.
    #[test]
    fn withholding_every_family_leaves_only_the_agents_core() {
        let none: std::collections::BTreeSet<McpFamily> = std::collections::BTreeSet::new();
        let mut thread = names_of(&forge_server_families(
            SessionKind::Thread,
            &none,
            Some(MockSystemOneFacade::new().into_arc()),
        ));
        thread.sort();
        let mut expected: Vec<String> =
            ["agents__handoff", "agents__list", "agents__send_message", "agents__whoami"]
                .into_iter()
                .map(str::to_owned)
                .chain(forge_browser::tools::specs::specs().iter().map(|spec| spec.name.to_owned()))
                // The document hand-off and the settings tools are always-on
                // beside the browser.
                .chain(
                    [
                        "documents__hand_off",
                        "settings__index",
                        "settings__get",
                        "settings__set",
                        "settings__unset",
                    ]
                    .into_iter()
                    .map(str::to_owned),
                )
                // The terminal is any-caller and always on, like the browser.
                .chain(
                    [
                        "terminal__open",
                        "terminal__write",
                        "terminal__read",
                        "terminal__wait",
                        "terminal__resize",
                        "terminal__close",
                        "terminal__hand_off",
                        "terminal__run",
                    ]
                    .into_iter()
                    .map(str::to_owned),
                )
                .collect();
        expected.sort();
        assert_eq!(
            thread, expected,
            "a withheld family leaves no trace, and the browser core is not one"
        );

        let orchestrator = names_of(&forge_server_families(SessionKind::Orchestrator, &none, None));
        assert!(orchestrator.contains(&"agents__spawn".to_owned()), "{orchestrator:?}");
        assert!(
            !orchestrator.iter().any(|name| {
                name.starts_with("cron__")
                    || name.starts_with("systemone__")
                    || name.starts_with("slack__")
            }),
            "no toggleable family registers for an orchestrator with everything withheld: {orchestrator:?}"
        );
    }

    /// The documents tool's own tests inject the flag, so only a built
    /// server proves it comes from the caller's families.
    #[tokio::test]
    async fn the_document_hand_off_knows_whether_the_session_has_review() {
        let withheld: std::collections::BTreeSet<McpFamily> =
            McpFamily::all().into_iter().filter(|family| *family != McpFamily::Review).collect();
        for (families, expected) in [
            (McpFamily::all(), "read them back with review__get"),
            (withheld, "spawned without the `review` MCP family"),
        ] {
            let documents = MockDocumentFacade::new();
            *documents.answer.lock() = Ok((
                "/proj/docs/plan.md".to_owned(),
                forge_primitives::document::DocumentHandOffEnding::Approve {
                    review_id: Some("r-9".to_owned()),
                    note: None,
                },
            ));
            let server = build_forge_server(
                ForgeServerFacades {
                    workspace: MockWorkspaceFacade::new().into_arc(),
                    threads: MockThreadFacade::new().into_arc(),
                    browser: MockBrowserFacade::new().into_arc(),
                    terminal: forge_terminal::tools::facade::MockTerminalFacade::new().into_arc(),
                    documents: documents.into_arc(),
                    review: MockReviewFacade::new().into_arc(),
                    cron: Arc::new(forge_tools::cron::CronTools::new(
                        MockCronFacade::new().into_arc(),
                        SessionSlot::from_str_for_test("caller"),
                    )),
                    gotify: MockGotifyFacade::new().into_arc(),
                    slack: Some(Arc::new(SlackTools::new(
                        MockSlackFacade::new().into_arc(),
                        SessionSlot::from_str_for_test("caller"),
                    ))),

                    settings: MockSettingsFacade::new().into_arc(),
                    tasks: MockTasksFacade::new().into_arc(),
                    systemone: None,
                    voice: silent_voice(),
                    vault: None,
                },
                &families,
                &fake_key("test"),
                SessionKind::Thread,
            );
            let answer = server
                .dispatch(&forge_sdk::mcp::protocol::JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(serde_json::json!(1)),
                    method: "tools/call".to_owned(),
                    params: Some(serde_json::json!({
                        "name": "documents__hand_off",
                        "arguments": { "path": "docs/plan.md", "reviewable": true },
                    })),
                })
                .await
                .expect("a tools/call is answered");
            let result = serde_json::to_value(answer.result.expect("the call is answered"))
                .expect("serializes");
            assert!(
                result["content"][0]["text"].as_str().is_some_and(|text| text.contains(expected)),
                "expected '{expected}' in {result}",
            );
        }
    }

    /// A narrow selection registers exactly the core plus the chosen
    /// family.
    #[test]
    fn a_cron_only_selection_registers_the_core_and_cron() {
        let families: std::collections::BTreeSet<McpFamily> =
            [McpFamily::Cron].into_iter().collect();
        let mut names = names_of(&forge_server_families(SessionKind::Thread, &families, None));
        names.sort();
        let mut expected: Vec<String> =
            ["agents__handoff", "agents__list", "agents__send_message", "agents__whoami"]
                .into_iter()
                .map(str::to_owned)
                .chain(forge_browser::tools::specs::specs().iter().map(|spec| spec.name.to_owned()))
                .chain(
                    [
                        "documents__hand_off",
                        "settings__index",
                        "settings__get",
                        "settings__set",
                        "settings__unset",
                    ]
                    .into_iter()
                    .map(str::to_owned),
                )
                .chain(
                    ["cron__create", "cron__delete", "cron__list"].into_iter().map(str::to_owned),
                )
                // The terminal is any-caller and always on, so a cron-only
                // selection still carries its eight tools.
                .chain(
                    [
                        "terminal__open",
                        "terminal__write",
                        "terminal__read",
                        "terminal__wait",
                        "terminal__resize",
                        "terminal__close",
                        "terminal__hand_off",
                        "terminal__run",
                    ]
                    .into_iter()
                    .map(str::to_owned),
                )
                .collect();
        expected.sort();
        assert_eq!(names, expected, "{names:?}");
    }

    /// A stored selection resolves to the canonical set: absent and
    /// empty both mean every family, known names land in wire order, and
    /// a name no longer selectable is dropped rather than widening or
    /// narrowing the surface silently.
    #[test]
    fn stored_family_names_resolve_to_the_canonical_set() {
        assert_eq!(resolve_mcp_families(None), McpFamily::all(), "absent means every family");
        assert_eq!(resolve_mcp_families(Some(&[])), McpFamily::all(), "empty means every family");

        let stored = vec!["slack".to_owned(), "cron".to_owned()];
        assert_eq!(
            resolve_mcp_families(Some(&stored)),
            [McpFamily::Review, McpFamily::Cron, McpFamily::Slack].into_iter().collect(),
            "known names resolve into the set"
        );

        let with_unknown = vec!["bogus".to_owned(), "tasks".to_owned()];
        assert_eq!(
            resolve_mcp_families(Some(&with_unknown)),
            [McpFamily::Review, McpFamily::Tasks].into_iter().collect(),
            "an unknown name is dropped"
        );
    }

    /// `review` is always on for every thread: a stored row that narrows
    /// everything else still resolves WITH it, so a thread can answer a
    /// review on its own branch however its orchestrator narrowed the surface.
    /// This is the single source of the rule - the spawn's server build
    /// and the prompt composer both read this set.
    #[test]
    fn review_is_always_on_however_the_row_narrows() {
        let tasks = vec!["tasks".to_owned()];
        assert_eq!(
            resolve_mcp_families(Some(&tasks)),
            [McpFamily::Review, McpFamily::Tasks].into_iter().collect(),
            "a narrowed selection resolves with review",
        );

        let empty: Vec<String> = Vec::new();
        let cron = vec!["cron".to_owned()];
        let corrupt = vec!["bogus".to_owned()];
        for stored in
            [None, Some(empty.as_slice()), Some(cron.as_slice()), Some(corrupt.as_slice())]
        {
            assert!(
                resolve_mcp_families(stored).contains(&McpFamily::Review),
                "review is in every resolved set: {stored:?}",
            );
        }
    }

    /// One line per withheld family, in wire order; the present family
    /// gets none, and nothing withheld means no lines at all.
    #[test]
    fn withheld_lines_are_pinned_verbatim() {
        let none: BTreeSet<McpFamily> = BTreeSet::new();
        assert_eq!(
            withheld_family_lines(&none),
            [
                "This session has no `review__*` tools. Review threads for your work are handled through your orchestrator - ask it to relay findings or to post your replies.",
                "This session has no `cron__*` tools. You cannot schedule durable work; ask your orchestrator to set up any recurring task.",
                "This session has no `tasks__*` tools. The project task list is not yours to edit; report status to your orchestrator instead.",
                "This session has no `gotify__*` tools. Notifications from Gotify do not reach you; your orchestrator carries anything urgent.",
                "This session has no `slack__*` tools. Channel reads and posts go through your orchestrator.",
                "This session has no `systemone__*` decision tools. When a decision is material and not obvious, route it to your orchestrator instead of guessing.",
                "This session has no `voice__*` tools. The person listening cannot hear this session; put anything they should know in your message to your orchestrator.",
                "This session has no `vault__*` tools. Credentials in the vault are not reachable from this session; ask your orchestrator to read or change them.",
            ],
        );

        let slack_only: BTreeSet<McpFamily> = [McpFamily::Slack].into_iter().collect();
        let lines = withheld_family_lines(&slack_only);
        assert_eq!(
            lines.len(),
            McpFamily::ALL.len() - 1,
            "one family is present, so every other family is withheld",
        );
        for line in &lines {
            assert!(!line.contains("slack__"), "the present family gets no line: {line}");
        }
        assert!(withheld_family_lines(&McpFamily::all()).is_empty(), "nothing withheld, no lines");
    }

    /// The config gate reaches the EFFECTIVE set - what the build injects
    /// and what the prompt composer sees - so a selected-but-disabled
    /// systemone reads as withheld on both.
    #[test]
    fn the_config_gate_reaches_the_effective_set() {
        let selected = vec!["systemone".to_owned(), "tasks".to_owned()];
        assert_eq!(
            effective_mcp_families(Some(&selected), true, true, true),
            [McpFamily::Review, McpFamily::Tasks, McpFamily::Systemone].into_iter().collect(),
        );
        assert_eq!(
            effective_mcp_families(Some(&selected), false, true, true),
            [McpFamily::Review, McpFamily::Tasks].into_iter().collect(),
            "a disabled [systemone] cannot be part of the effective set",
        );

        let all_without_config = effective_mcp_families(None, false, true, true);
        assert!(!all_without_config.contains(&McpFamily::Systemone));
        assert_eq!(
            all_without_config.len(),
            McpFamily::ALL.len() - 1,
            "systemone is the only family this gate removes",
        );
    }

    /// `[tts]` off removes the voice family from the effective set too, so
    /// the prompt's withheld line and the tools agree.
    #[test]
    fn a_disabled_tts_removes_voice_from_the_effective_set() {
        let all_without_voice = effective_mcp_families(None, true, false, true);
        assert!(!all_without_voice.contains(&McpFamily::Voice));
        assert_eq!(
            all_without_voice.len(),
            McpFamily::ALL.len() - 1,
            "voice is the only family this gate removes",
        );
        assert!(
            withheld_family_lines(&all_without_voice).iter().any(|line| line.contains("voice__")),
            "the prompt says the family is absent",
        );
    }

    /// `[vault]` absent removes the vault family from the effective set too,
    /// so the tools and the thread's prompt agree on the double gate.
    #[test]
    fn an_absent_vault_removes_it_from_the_effective_set() {
        let all_without_vault = effective_mcp_families(None, true, true, false);
        assert!(!all_without_vault.contains(&McpFamily::Vault));
        assert_eq!(
            all_without_vault.len(),
            McpFamily::ALL.len() - 1,
            "vault is the only family this gate removes",
        );
        assert!(
            withheld_family_lines(&all_without_vault).iter().any(|line| line.contains("vault__")),
            "the prompt says the family is absent",
        );
    }

    /// The config gate reaches the COMPOSER too: a selected-but-disabled
    /// systemone produces its withheld line, which is what the spawn
    /// description promises a thread it was not given.
    #[test]
    fn a_disabled_systemone_still_produces_its_withheld_line() {
        let selected = vec!["systemone".to_owned()];
        let line = "This session has no `systemone__*` decision tools. When a decision is material and not obvious, route it to your orchestrator instead of guessing.";
        assert!(
            !withheld_family_lines(&effective_mcp_families(Some(&selected), true, true, true))
                .contains(&line),
            "with the section on, the family is present and gets no line",
        );
        assert!(
            withheld_family_lines(&effective_mcp_families(Some(&selected), false, true, true))
                .contains(&line),
            "[systemone] off is withheld for the thread's prompt as well as its tools",
        );
    }

    /// The two groups a spawn CANNOT list are refused by name, saying they
    /// are always on: a caller listing one is asking for a narrower surface
    /// than the one it already has, and `unknown family` would send it
    /// looking for a spelling.
    #[test]
    fn the_always_on_groups_are_refused_by_name() {
        for (name, why) in [("agents", "thread"), ("browser", "session")] {
            let refused = canonical_mcp_families(&[name.to_owned()])
                .expect_err("an always-on group cannot be listed");
            assert!(refused.contains(name), "the refusal names it: {refused}");
            assert!(
                refused.contains("always on") && refused.contains(why),
                "and says it is always on for every {why}: {refused}",
            );
            assert!(!refused.contains("unknown"), "it is not a spelling problem: {refused}");
        }
    }

    /// `review` is accepted in a selection even though it is always on:
    /// old calls and stored rows list it, and refusing it would break them
    /// for no gain. It is the one always-on group a caller may still name.
    #[test]
    fn review_is_accepted_in_a_selection_as_redundant() {
        assert_eq!(
            canonical_mcp_families(&["review".to_owned()]),
            Ok(Some(vec!["review".to_owned()])),
            "listing the always-on review family is accepted, not refused",
        );
    }

    /// A stored row holding only unselectable names is corrupt, not a
    /// selection of nothing: it fails open to every family the way an
    /// unreadable row does, never to agents-only beside a withheld line
    /// per family.
    #[test]
    fn an_all_corrupt_selection_fails_open() {
        let corrupt = vec!["bogus".to_owned(), "agents".to_owned()];
        assert_eq!(
            resolve_mcp_families(Some(&corrupt)),
            McpFamily::all(),
            "a row nothing valid survives from reads as absent",
        );
    }

    /// The family set and the systemone client are independent gates: a
    /// set naming systemone injects nothing when the section is off, and
    /// a set omitting it injects nothing even when a client exists.
    #[test]
    fn the_family_set_and_the_systemone_client_gate_independently() {
        let without_systemone: std::collections::BTreeSet<McpFamily> =
            McpFamily::all().into_iter().filter(|family| *family != McpFamily::Systemone).collect();
        let names = names_of(&forge_server_families(
            SessionKind::Thread,
            &without_systemone,
            Some(MockSystemOneFacade::new().into_arc()),
        ));
        assert!(
            !names.iter().any(|name| name.starts_with("systemone__")),
            "a client alone does not inject the family: {names:?}"
        );

        let names = names_of(&forge_server_families(SessionKind::Thread, &McpFamily::all(), None));
        assert!(
            !names.iter().any(|name| name.starts_with("systemone__")),
            "[systemone] off injects nothing however the set reads: {names:?}"
        );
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

    #[test]
    fn the_server_is_named_forge_for_every_session_kind() {
        // The SDK auto-approve fast-path matches `mcp__forge__` once, so
        // every group has to share the server name.
        for kind in [SessionKind::Orchestrator, SessionKind::Thread] {
            let debug = format!("{:?}", forge_server(kind));
            assert!(
                debug.contains("name: \"forge\""),
                "server name must be 'forge'; debug: {debug}"
            );
        }
    }
}
