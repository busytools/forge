use super::*;
use crate::protocol::{Command, SessionChoice, ThreadSpawnReply};

/// The `demo` project's orchestrator slot, which the fixtures in this module
/// boot.
fn orchestrator_slot() -> SessionSlot {
    SessionSlot::orchestrator("TestOrg", "demo")
}

/// A live thread entry for the `demo` project, keyed by the slot the
/// thread's spawn names - the triple `thread_lookup_for_session`
/// matches on.
fn thread_entry(label: &str) -> crate::threads::ThreadEntry {
    crate::threads::ThreadEntry {
        label: label.to_owned(),
        charter: "test".to_owned(),
        slot: SessionSlot::thread("TestOrg", "demo", label),
        session_id: None,
        spawn_nonce: crate::threads::test_spawn_nonce(),
        status: forge_primitives::ThreadLiveness::Running,
        spawned_at: std::time::SystemTime::UNIX_EPOCH,
        spawned_by: orchestrator_slot(),
        needs_tag: false,
        is_git_repo_at_spawn: false,
        cwd: None,
        diagnostic: None,
        kick: None,
    }
}

/// Seed a project into the stub workspace and hand back the
/// `LoadedProject` a spawn resolves it to.
fn seed_project_and_return(ws: &Workspace, name: &str, path: &str) -> LoadedProject {
    ws.seed_test_project(name, path);
    ws.find_project_view_by_name(name).expect("seeded project")
}

/// The tool names the per-session `forge` MCP server registers for
/// `kind`, composed exactly as the spawn path composes them. Read
/// off the server's debug listing rather than substring-searched in
/// it, so a description naming a tool cannot answer for the
/// registration.
fn forge_tool_surface(
    workspace: &Arc<Workspace>,
    kind: crate::protocol::SessionKind,
) -> Vec<String> {
    let server = crate::mcp::build_forge_server(
        crate::mcp::ForgeServerFacades {
            workspace: crate::mcp::peers::facade::ProdWorkspaceFacade::from_arc(workspace),
            threads: crate::mcp::threads::facade::ProdThreadFacade::from_arc(workspace),
            browser: crate::mcp_host::browser::ProdBrowserFacade::from_workspace(workspace),
            terminal: crate::mcp_host::terminal::ProdTerminalFacade::from_workspace(workspace),
            documents: crate::mcp_host::documents::ProdDocumentFacade::from_workspace(workspace),
            review: crate::mcp::review::facade::ProdReviewFacade::from_arc(workspace),
            cron: workspace.cron_tools(SessionSlot::from_str_for_test("caller")),
            gotify: crate::mcp::gotify::facade::ProdGotifyFacade::from_arc(workspace),
            slack: Some(workspace.slack_tools(SessionSlot::from_str_for_test("caller"))),
            settings: crate::mcp_host::settings::ProdSettingsFacade::from_arc(workspace),
            vault: None,
            tasks: crate::mcp::tasks::facade::ProdTasksFacade::from_arc(workspace),
            voice: workspace.voice_service(),
            systemone: workspace.systemone.read().as_ref().map(|client| {
                forge_system_one::tools::facade::ProdSystemOneFacade::new(std::sync::Arc::clone(
                    client,
                ))
                .into_arc()
            }),
        },
        &crate::mcp::McpFamily::all(),
        &SessionSlot::from_str_for_test("caller"),
        kind,
    );
    let debug = format!("{server:?}");
    let (_, tools) = debug.split_once("tools: [").expect("debug lists the tool names");
    let (tools, _) = tools.split_once(']').expect("the tool list is closed");
    tools
        .split(", ")
        .map(|name| name.trim_matches('"').to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}

/// The guard refuses a second claim while the first is outstanding.
/// Holding the claim directly is all this needs - the blocked branch
/// is unreachable only when claim and release share one call, which
/// is a property of the callers rather than of the guard.
#[test]
fn respawn_guard_refuses_a_second_claim() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = ProjectKey::new("proj");
    assert!(ws.try_claim_respawn(&key), "an unclaimed guard grants");
    assert!(!ws.try_claim_respawn(&key), "a claimed guard refuses");
    ws.release_respawn(&key);
    assert!(ws.try_claim_respawn(&key), "release makes it claimable again");
}

/// The `forge-` and `forge_` tokens in `preamble` that name neither a
/// shipped agent nor a shipped skill.
fn preamble_token_violations(preamble: &str) -> Vec<String> {
    let is_token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '/' | '~');
    let agents = forge_skills::shipped_agents();
    let skills = forge_skills::shipped_skills();
    let mut violations = Vec::new();
    for token in preamble.split(|c: char| !is_token(c)) {
        let token = token.trim_end_matches(':');
        let forge_prefixed = token.starts_with("forge-") || token.starts_with("forge_");
        if forge_prefixed
            && token.len() > "forge-".len()
            && !agents.iter().any(|agent| agent.name == token)
            && !skills.iter().any(|skill| skill.name == token)
            && !matches!(token, "forge-driven" | "forge-reserved" | "forge-sdk" | "forge-specific")
        {
            violations.push(format!("the delegation preamble names unknown '{token}'"));
        }
    }
    violations
}

/// A thread must not receive the delegation block. It instructs the
/// reader to call `agents__spawn`, which is orchestrator-only, so a
/// thread given it would be told to call a tool that refuses it. The
/// orchestrator half is the control: without it, a helper that did
/// nothing at all would still satisfy the assertion above. The negative
/// pin keeps the charter the sole carrier of the delegation default.
#[test]
fn only_a_orchestrator_session_gets_the_delegation_block() {
    let mut thread = SessionLaunchSettings::default();
    Workspace::apply_orchestrator_delegation(&mut thread, crate::protocol::SessionKind::Thread);
    assert_eq!(thread.delegation_preamble, None, "a thread gets no delegation block");

    let mut orchestrator = SessionLaunchSettings::default();
    Workspace::apply_orchestrator_delegation(
        &mut orchestrator,
        crate::protocol::SessionKind::Orchestrator,
    );
    let preamble = orchestrator.delegation_preamble.expect("an orchestrator does get it");
    assert!(
        preamble.contains("agents__spawn")
            && preamble.contains("always opens the thread in YOUR project"),
        "an orchestrator does get it",
    );
    assert!(
        preamble.contains("despawn it only once the purpose you spawned it for is finished"),
        "the preamble states the purpose rule: {preamble}",
    );
    for (clause, why) in [
        (
            "any PR in another repository it opened or submitted (an upstream or third-party \
                 PR)",
            "the upstream and third-party PRs a cut's purpose includes",
        ),
        (
            "the thread itself holds a row it owns on a `tasks__wait` `kind: resource` wait \
                 naming that open PR in `detail`, or stays live without a row",
            "the thread holds its own row or stays live without one",
        ),
        (
            "a thread whose output is not a PR, and that is not a long-running thread, \
                 finishes at hand-over when it has no cut with an open PR",
            "the non-PR endpoint",
        ),
        (
            "a long-running thread's purpose ends only when the user ends it or says it is \
                 no longer wanted",
            "the long-running endpoint",
        ),
    ] {
        assert!(
            preamble.contains(clause),
            "the delegation preamble does not carry the purpose rule ({why}): {clause}"
        );
    }
    assert!(!preamble.contains("truly done"), "the old despawn wording is gone: {preamble}");
    for (clause, why) in [
        (
            "Threads build the cut, and their builds fan out to file-disjoint \
                 implementer-family subagents",
            "the build fan-out half",
        ),
        (
            "builds fan out to file-disjoint implementer-family subagents \
                 (forge-rust-implementer, forge-ts-implementer, forge-python-implementer, \
                 forge-implementer; forge-frontend-builder for a visible UI change)",
            "the preamble names the implementer family and the UI builder",
        ),
        (
            "a single-slice build - one file, or several that cannot be split - hands the \
                 edit to one implementer-family subagent, and the thread stays the context holder",
            "the single-slice hand-off",
        ),
        (
            "a build is edited inline only when one of three exceptions is named - a tool \
                 a slice's subagent lacks, a shared file that must stay serialized, or a \
                 direct conversation in one of the four direct cases - and only the affected \
                 slice stays inline; the other slices still fan out",
            "the bounded inline exceptions",
        ),
        (
            "The four direct cases are non-convergence, a look (a preview the user \
                 looks at directly, or the board's `verify: user` look), a fact only the \
                 user has, and the brainstorm the thread owns",
            "the four direct cases are defined where the exception names them",
        ),
        (
            "Review-round fixes are the thread's, dispatched to the implementer family (or \
                 forge-frontend-builder for a visible UI change) with one commit per finding",
            "review-round fixes are dispatched, not fixed inline",
        ),
        (
            "Every dispatch names a `subagent_type`; never dispatch `general-purpose` where \
                 a forge agent or `Explore` fits",
            "the type rule",
        ),
        ("Reviews fan out as subagent waves, not threads", "the review wave half"),
        (
            "a long-lived reviewer thread the user keeps is the one sanctioned exception",
            "the sanctioned long-lived reviewer",
        ),
    ] {
        assert!(
            preamble.contains(clause),
            "the delegation preamble does not carry the fan-out sentence ({why}): {clause}"
        );
    }
    let token_violations = preamble_token_violations(&preamble);
    assert!(token_violations.is_empty(), "{token_violations:?}");
    let stale = format!("{preamble} forge-no-such-agent");
    assert_eq!(
        preamble_token_violations(&stale),
        vec!["the delegation preamble names unknown 'forge-no-such-agent'".to_owned()],
        "a stale name in the preamble is reported",
    );
    assert!(
        !preamble.contains("subagents review"),
        "the retired split of build and review is gone",
    );
    assert!(
        !preamble.contains("one-file or unsplittable build stays inline"),
        "the retired unsplittable inline allowance must not come back",
    );
    assert!(
        preamble.contains(
            "A work cut - one feature, one issue, one fix - lands whole: one branch, one \
                 review, one look, one merge. Never slice it into pieces that land one after \
                 another."
        ),
        "the handle and the ban, through the ban's period, are pinned together - the same \
             sentence the conduct block and the charter carry",
    );
    assert!(
        preamble.contains(
            "A feature waits for the user's own look before its merge; a fix merges after \
                 the review loop, on the user's press."
        ),
        "the look's scope is pinned",
    );
    assert!(
        preamble.contains(
            "A plan, spec or design the user must review reaches them through \
                 `documents__hand_off` with `reviewable: true` and `reason`: what the \
                 person should do with it, never as a path in chat"
        ),
        "the document hand-off is how a reviewable plan reaches the user",
    );
    for (clause, why) in [
        (
            "Run independent pieces in parallel, up to the project's capacity",
            "the parallel-by-default headline",
        ),
        ("a merge conflict is not, by itself, a reason to hold a piece", "the conflict rule"),
        (
            "Only genuine shared-state ordering serializes: one in-flight migration \
                 sequence, main's merge queue, a release/version line",
            "the shared-state list",
        ),
        ("Before you park a dispatch decision", "the dispatch cue's moment"),
        (
            "put the enumerated options to systemone__ask_choice when your tools include it",
            "the dispatch cue and its guard",
        ),
        ("without it decide a non-obvious dispatch yourself", "the dispatch fallback"),
    ] {
        assert!(
            preamble.contains(clause),
            "the delegation preamble does not carry the parallel rule ({why}): {clause}"
        );
    }
    assert!(
        !preamble.contains("doing the work yourself"),
        "the charter, not this block, carries the delegation default",
    );
    // The preamble is orchestrator-facing text, and an orchestrator's
    // launch denies the replaced CLI tools: naming one here sends it to a
    // surface it does not have. The charter carries the same test in
    // `spawn`.
    for tool in [
        "CronCreate",
        "CronDelete",
        "CronList",
        "TaskCreate",
        "TaskGet",
        "TaskList",
        "TaskUpdate",
        "SendMessage",
        "ListAgents",
        "Workflow",
        "RemoteTrigger",
    ] {
        assert!(
            !preamble.contains(tool),
            "the delegation preamble must not name the blocked CLI tool {tool}",
        );
    }
}

/// The preamble's closing sentence carries the waiting-period rule: the
/// holder asks and records, and the orchestrator records nothing for a
/// thread-held row.
#[test]
fn the_orchestrator_preamble_carries_the_waiting_period_rule() {
    assert!(
        ORCHESTRATOR_DELEGATION_PREAMBLE.contains(
            "a thread holding the row asks directly, records the answer on the row itself \
                 with `tasks__answer`, and messages you the outcome with `agents__send_message`, \
                 and you record nothing for an ask on a row a thread holds"
        ),
        "the preamble carries the holder-asks rule",
    );
    assert!(
        ORCHESTRATOR_DELEGATION_PREAMBLE.contains(
            "An ask the user must answer is raised as a wait on the task board with its \
                 waiting period (its `due`, kept when parked), except a thread's four direct \
                 cases, which the thread asks directly in its own chat, not minted as board \
                 asks (a look's row still carries its `verify: user` park): for a look, the \
                 thread shows the proof in the chat as screenshots or measured evidence - \
                 never a `documents__hand_off` reviewable card or a `browser_hand_off` - and \
                 asks the user directly with `AskUserQuestion` (approve or send back), then \
                 messages the outcome to you; you record the user's approve, quoted, with \
                 `tasks__approve` (a send-back: the row's existing detail with the user's \
                 words composed onto it, re-sent whole (`tasks__get` first) as the row moves \
                 back to in_progress with `tasks__update`, then the owner told to resume with \
                 `agents__send_message`); the orchestrator holding a look \
                 shows the proof and asks the user directly itself; you never re-ask a \
                 question a thread is putting or has put to the user; a parked look stays \
                 exempt past its due and never runs a default; an unparked look's due default \
                 still runs (`escalate`/`reask` send the orchestrator a message and spend or \
                 re-arm the deadline; `expire` cancels the row) but the look never becomes a \
                 due-initiated direct ask and keeps its own approve/send-back path; a snoozed \
                 look is not named in the drive's nudge and no thread is nudged for it while \
                 its snooze holds"
        ),
        "the preamble names the thread's direct-case carve-out and the look's defaults \
             and snoozed rule",
    );
    assert!(
        ORCHESTRATOR_DELEGATION_PREAMBLE.contains(
            "an ask you need answered now - the answer changes what this turn does and \
                 nothing else can run - is minted with `tasks__wait` first: on a row you hold \
                 you ask it directly at once with `AskUserQuestion` and record its answer on \
                 the row with `tasks__answer`, while on a thread's row you mint it and tell \
                 the holding thread to ask, and that thread asks directly at once, records the \
                 answer on the row itself with `tasks__answer`, and messages you the outcome \
                 with `agents__send_message`"
        ),
        "the preamble mints the row before a needed-now direct ask and names the asker",
    );
    assert!(
        ORCHESTRATOR_DELEGATION_PREAMBLE.contains(
            "a row whose holding thread is gone - failed or despawned; a sleeping thread is \
                 nudged at its next start and is not gone - or an ask on an unowned row - a row \
                 with no owner, never a row that was never minted, which `tasks__wait` refuses \
                 until taken - is taken by you with `tasks__update` `owner: \"orchestrator\"` \
                 before you ask and record it"
        ),
        "the preamble defines a gone holder and an unowned row",
    );
    assert!(
        ORCHESTRATOR_DELEGATION_PREAMBLE.contains(
            "while the period runs an unparked, unsnoozed ask is re-surfaced with \
                 `tasks__raise`"
        ),
        "the preamble qualifies the re-surface duty",
    );
    assert!(
        !ORCHESTRATOR_DELEGATION_PREAMBLE.contains(
            "An ask the user must answer is raised as a wait on the task board; an ask you \
                 need answered now goes to the user directly"
        ),
        "the retired sentence is gone",
    );
}

/// A respawn rebuilds both of an orchestrator's blocks. They are stamped at spawn
/// and the store holds no charter for an orchestrator row, so a `/new`, a
/// `/resume` or a handoff used to hand back an orchestrator with neither its
/// mission nor its delegation rules - and a handoff that quietly did
/// that is the bug this pins. A thread's respawn gets neither: its
/// charter comes from its own stored row.
#[test]
fn a_respawn_rebuilds_an_orchestrators_charter_and_preamble() {
    let (ws, _rx) = Workspace::testing_stub();
    let (owner, _owner_rx) = Workspace::testing_stub_handle();
    let owner = Arc::new(owner);
    let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
    let mut settings = SessionLaunchSettings::default();
    let _ = ws.stamp_respawn_overrides(&orchestrator, "new-id", &owner, &mut settings);
    assert!(
        settings
            .charter
            .as_deref()
            .is_some_and(|charter| charter.contains("You are the orchestrator for this project")),
        "the orchestrator's mission survives the respawn: {:?}",
        settings.charter,
    );
    assert!(settings.delegation_preamble.is_some(), "and so do its delegation rules");

    let thread = SessionSlot::thread("TestOrg", "forge", "handoff-cut");
    let mut thread_settings = SessionLaunchSettings::default();
    let _ = ws.stamp_respawn_overrides(&thread, "new-id", &owner, &mut thread_settings);
    assert!(thread_settings.charter.is_none(), "a thread's charter is its own row's");
    assert!(
        thread_settings.delegation_preamble.is_none(),
        "and a thread is never given the orchestrator-only block",
    );
}

/// A thread's respawn keeps the documents root its project derives:
/// `/new`, `/resume` and a handoff re-spawn through `stamp_respawn_overrides`
/// rather than the cold spawn, so the root is stamped before the kind
/// branch and reaches a thread as well as its orchestrator.
#[test]
fn thread_respawn_keeps_documents_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical base");
    let project_path = base.join("doc-craft-respawn-project");
    assert!(!project_path.exists(), "the project path is absent");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    let (owner, _owner_rx) = Workspace::testing_stub_handle();
    let owner = Arc::new(owner);
    ws.seed_test_project("docraft", &project_path.to_string_lossy());
    // The canonical resolved path keys the root independently of
    // `project_key_for_project_path`.
    let expected = forge_sdk::projects_dir_for(dir.path())
        .join(forge_userdata::catalog::scan::project_key_for_directory(Some(
            project_path.to_string_lossy().as_ref(),
        )))
        .join("documents");

    let thread = SessionSlot::thread("TestOrg", "docraft", "handoff-cut");
    let mut settings = SessionLaunchSettings::default();
    let _ = ws.stamp_respawn_overrides(&thread, "new-id", &owner, &mut settings);
    assert_eq!(
        settings.documents_root.as_deref(),
        expected.to_str(),
        "a thread respawn keeps the project's documents root",
    );

    let orchestrator = SessionSlot::orchestrator("TestOrg", "docraft");
    let mut orchestrator_settings = SessionLaunchSettings::default();
    let _ = ws.stamp_respawn_overrides(&orchestrator, "new-id", &owner, &mut orchestrator_settings);
    assert_eq!(
        orchestrator_settings.documents_root.as_deref(),
        expected.to_str(),
        "and so does the orchestrator's",
    );
}

/// A respawn starts on the engine the config names now. `/new`,
/// `/resume` and a handoff re-spawn on a pooled handle, where the
/// cold-spawn stamp never runs; a stale engine arriving on the command
/// is overwritten, because the config is the only source - for an orchestrator,
/// and for any thread whose own row names no engine. A thread that
/// stated one keeps it, which the sibling test below pins.
#[test]
fn a_respawn_launches_on_the_projects_engine() {
    use forge_agent::client::{Engine, EngineScope, EngineSetting};

    let (ws, _rx) = Workspace::testing_stub();
    let (owner, _owner_rx) = Workspace::testing_stub_handle();
    let owner = Arc::new(owner);
    ws.seed_test_project_with_engine("engine-proj", "/tmp/engine-respawn", Engine::Cli);
    let orchestrator = SessionSlot::orchestrator("TestOrg", "engine-proj");
    let domain = ws.register_domain_session(orchestrator.clone(), None);
    ws.pool.lock().insert(
        orchestrator.clone(),
        PooledAgent {
            handle: Arc::clone(&owner),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "old-id".to_owned(),
        },
    );
    let mut settings = SessionLaunchSettings::default();
    let _ = ws.stamp_respawn_overrides(&orchestrator, "new-id", &owner, &mut settings);
    assert_eq!(
        settings.engine.as_ref().map(|engine| engine.engine),
        Some(Engine::Cli),
        "a /new on the seat runs the CLI its project names",
    );
    assert_eq!(
        domain.lock().configured_engine,
        Some(Engine::Cli),
        "and the seat's record moves with the stamp, so the header redraws it",
    );

    // A project with no engine key clears one a caller carried, so a
    // reload back to the built-in takes effect at the next spawn.
    ws.seed_test_project("plain-proj", "/tmp/engine-plain");
    let plain = SessionSlot::orchestrator("TestOrg", "plain-proj");
    let plain_domain = ws.register_domain_session(plain.clone(), None);
    plain_domain.lock().configured_engine = Some(Engine::Cli);
    assert_eq!(
        plain_domain.lock().configured_engine,
        Some(Engine::Cli),
        "the fixture starts with a CLI stamp on the record",
    );
    ws.pool.lock().insert(
        plain.clone(),
        PooledAgent {
            handle: Arc::clone(&owner),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "old-id".to_owned(),
        },
    );
    let mut stale = SessionLaunchSettings {
        engine: Some(EngineSetting {
            engine: Engine::Cli,
            scope: EngineScope::Org { org: "Stale".to_owned() },
        }),
        ..SessionLaunchSettings::default()
    };
    let _ = ws.stamp_respawn_overrides(&plain, "new-id", &owner, &mut stale);
    assert_eq!(
        stale.engine.as_ref().map(|engine| engine.engine),
        Some(Engine::Forge),
        "nothing names an engine, so the launch carries the built-in",
    );
    assert_eq!(
        plain_domain.lock().configured_engine,
        None,
        "and a respawn back to the built-in clears the CLI stamp from the record",
    );
}

/// A thread that was spawned with its own engine keeps it on every
/// re-spawn, whichever engine that was. `/new`, `/resume` and a handoff
/// rebuild the launch from the thread's row, so a project key that
/// moved after the spawn does not move the thread - and an explicit
/// `cli` on the row is as binding as `forge`.
#[test]
fn a_respawn_keeps_a_threads_recorded_engine() {
    use forge_agent::client::{Engine, EngineScope, EngineSetting};

    let cases = [
        // (the thread's row, the project's key, the launch block, the
        // seat's record)
        (Engine::Forge, Engine::Cli, Some(Engine::Forge), None),
        (Engine::Cli, Engine::Forge, Some(Engine::Cli), Some(Engine::Cli)),
    ];
    for (recorded, project_engine, launch_engine, configured) in cases {
        let (ws, _rx) = Workspace::testing_stub();
        let (owner, _owner_rx) = Workspace::testing_stub_handle();
        let owner = Arc::new(owner);
        let dir = tempfile::tempdir().expect("tempdir");
        ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
        ws.seed_test_project_with_engine(
            "engine-proj",
            "/tmp/engine-respawn-thread",
            project_engine,
        );
        let project = ws.project_key_for_name("engine-proj").expect("seeded project");
        ws.record_thread_row(
            &project,
            "port-hand",
            "id-1",
            "charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            Some(recorded),
        )
        .expect("the thread's row");
        let thread = SessionSlot::thread("TestOrg", "engine-proj", "port-hand");
        let domain = ws.register_domain_session(thread.clone(), None);
        let seeded = match configured {
            Some(_) => None,
            None => Some(Engine::Cli),
        };
        domain.lock().configured_engine = seeded;
        assert_eq!(
            domain.lock().configured_engine,
            seeded,
            "the fixture starts the seat's record at the opposite of the expected value",
        );
        ws.pool.lock().insert(
            thread.clone(),
            PooledAgent {
                handle: Arc::clone(&owner),
                account: AccountKey("Acct".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "old-id".to_owned(),
            },
        );

        let mut settings = SessionLaunchSettings::default();
        let _ = ws.stamp_respawn_overrides(&thread, "new-id", &owner, &mut settings);

        assert_eq!(
            settings.engine,
            launch_engine.map(|engine| EngineSetting { engine, scope: EngineScope::SpawnArgument }),
            "the thread's recorded {recorded:?} outranks the project's {project_engine:?}",
        );
        assert_eq!(
            domain.lock().configured_engine,
            configured,
            "the seat's record keeps the thread's own engine when it is the non-default one",
        );
    }
}

/// `stamp_engine` trusts only the project the slot names: a project
/// carrying another org or name is treated as absent, so neither its
/// engine nor a thread row keyed under it can stamp the launch. The
/// matching project is the control.
#[test]
fn stamp_engine_ignores_a_project_that_does_not_match_the_slot() {
    use forge_agent::client::{Engine, EngineSetting};

    let (ws, _rx) = Workspace::testing_stub();
    ws.seed_test_project_with_engine("engine-proj", "/tmp/engine-mismatch", Engine::Cli);
    let matching_slot = SessionSlot::orchestrator("TestOrg", "engine-proj");
    let project = ws.project_for_slot(&matching_slot).expect("seeded project");
    assert_eq!(project.engine.engine, Engine::Cli, "the fixture project names cli");

    let mut control = SessionLaunchSettings::default();
    ws.stamp_engine(&matching_slot, Some(&project), &mut control);
    assert_eq!(
        control.engine.as_ref().map(|setting| &setting.engine),
        Some(&Engine::Cli),
        "the project the slot names stamps its engine",
    );

    let other_slot = SessionSlot::orchestrator("TestOrg", "other-proj");
    let mut settings = SessionLaunchSettings {
        engine: Some(EngineSetting::built_in()),
        ..SessionLaunchSettings::default()
    };
    ws.stamp_engine(&other_slot, Some(&project), &mut settings);
    assert_eq!(settings.engine, None, "a project naming another slot is treated as absent");
}

/// The role a spawn carries is the role it gets, and the slot's label
/// comes from the same value - so a thread cannot be handed a thread's
/// tool surface AND the orchestrator's address. A thread re-spawned by the
/// boot resume path was classified as Orchestrator while the key's shape was
/// the only signal, which hands it the orchestrator-only `agents__*` group; the
/// caller that knows the row is a thread now says so.
#[test]
fn a_thread_spawn_carries_its_label_and_a_thread_tool_surface() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = seed_project_and_return(&ws, "forge", "/tmp/role-thread");
    let role = crate::protocol::SpawnRole::Thread {
        label: "implementer".to_owned(),
        wrote_row: true,
        mcp_families: None,
        engine: None,
    };

    let slot = Workspace::slot_for_spawn(&role, &project);
    assert_eq!(slot.label(), "implementer", "the slot names the thread");
    let kind = if slot.is_orchestrator() {
        crate::protocol::SessionKind::Orchestrator
    } else {
        crate::protocol::SessionKind::Thread
    };
    assert!(
        !forge_tool_surface(&ws, kind).contains(&"agents__spawn".to_owned()),
        "and a thread's forge server carries no orchestrator-only verb",
    );
}

/// Controls for [`a_thread_spawn_carries_its_label_and_a_thread_tool_surface`]:
/// without a case that answers Orchestrator, a derivation answering Thread for
/// everything would satisfy it. The shape cases the old prefix test
/// read are unreachable here by construction - `slot_for_spawn` takes
/// no key, so a parse cannot be reintroduced without a signature
/// change - which is the stronger form of that pin.
#[test]
fn a_orchestrator_spawn_carries_no_label() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = seed_project_and_return(&ws, "forge", "/tmp/role-orchestrator");

    let slot = Workspace::slot_for_spawn(&crate::protocol::SpawnRole::Orchestrator, &project);
    assert!(slot.is_orchestrator(), "an orchestrator spawn carries the orchestrator label");
}

/// A tool surface for each kind, which is what the role gates: this is
/// the orchestrator half of the pair above, and it is the control that stops a
/// derivation answering Threadfor everything from satisfying the
/// thread case while stripping the orchestrator-only verbs from every orchestrator.
#[test]
fn a_orchestrator_tool_surface_keeps_its_orchestrator_only_verbs() {
    let (ws, _rx) = Workspace::testing_stub();
    assert!(
        forge_tool_surface(&ws, crate::protocol::SessionKind::Orchestrator)
            .contains(&"agents__spawn".to_owned()),
        "an orchestrator keeps the verbs only an orchestrator may call",
    );
}

#[test]
fn force_new_respawn_dispatches_threads_fresh() {
    // A force-new orchestrator came up fresh, so its threads do too: every
    // one dispatches with resume_existing = None.
    let (workspace, _update_rx) = Workspace::testing_stub();
    let dir = tempfile::tempdir().expect("tempdir");
    workspace
        .install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    workspace.seed_test_project("data-modules", "/tmp/force-new-data-modules");
    let key = workspace.project_key_for_name("data-modules").expect("seeded project");
    seed_thread_row(&workspace, &key, "steward");
    workspace.enable_test_dispatch_intercept();
    workspace.respawn_threads_for_orchestrator(
        &SessionSlot::from_str_for_test("orchestrator-uuid"),
        key,
        true, // force_new: the threads come up fresh, like their orchestrator
    );

    let dispatched = workspace.drain_test_dispatch_buffer();
    let spawns: Vec<&Command> =
        dispatched.iter().filter(|c| matches!(c, Command::SpawnThread { .. })).collect();
    assert_eq!(spawns.len(), 1, "force-new still spawns the stored thread");
    if let Command::SpawnThread { resume_existing, .. } = spawns[0] {
        assert!(resume_existing.is_none(), "force_new => thread spawns fresh (no resume)");
    }
}

/// A stub carrying one `proj-x` project (org `TestOrg`, path
/// `/tmp/proj-x`) over an empty store, plus the key that project
/// resolves under. The store is what the re-spawn wave reads, so a
/// test expecting a resume writes the label's row through
/// `record_session_id`. The tempdir must outlive the caller.
fn stub_with_thread_store() -> (Arc<Workspace>, ProjectKey, tempfile::TempDir) {
    let (workspace, _rx) = Workspace::testing_stub();
    workspace.seed_test_project("proj-x", "/tmp/proj-x");
    let dir = tempfile::tempdir().expect("tempdir");
    workspace
        .install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    let key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(Some(
        "/tmp/proj-x",
    )));
    (workspace, key, dir)
}

/// A `sessions` row for a `proj-x` thread: the shape the re-spawn
/// wave reads. `session_id` is absent unless a test writes one
/// through `record_session_id`, which is what makes the row resume
/// rather than re-deliver its kick.
fn thread_row(label: &str, kick: Option<&str>) -> crate::store::sessions::SessionRecord {
    crate::store::sessions::SessionRecord {
        org: "TestOrg".to_owned(),
        project: "proj-x".to_owned(),
        label: label.to_owned(),
        session_id: None,
        charter: Some(format!("dynamic charter for {label}")),
        kick: kick.map(str::to_owned),
        resume_kick: None,
        interactive: Some(false),
        seat_state: None,
        is_git_repo: None,
        mcp_families: None,
        cwd: None,
        engine: None,
    }
}

/// `proj-x` is a real git repo and `proj-y` is not, so the four
/// seeded rows below cut across the two axes the skip must not
/// confuse: whether the ROW says its thread runs in a worktree, and
/// whether the project path looks like a repo on disk. The two
/// disagreeing rows are the point - a predicate inferring gitness
/// from the filesystem gets both of them wrong.
fn seed_worktree_fixture(
    workspace: &Arc<Workspace>,
) -> (ProjectKey, ProjectKey, tempfile::TempDir, tempfile::TempDir) {
    let repo = tempfile::tempdir().expect("git project dir");
    run_git_in(repo.path(), &["init", "-q"]);
    let plain = tempfile::tempdir().expect("non-git project dir");
    workspace.seed_test_project("proj-x", repo.path().to_str().expect("utf8 repo path"));
    workspace.seed_test_project("proj-y", plain.path().to_str().expect("utf8 plain path"));
    // Only `present`'s worktree stands; the other three are gone.
    std::fs::create_dir_all(repo.path().join(".claude").join("worktrees").join("present"))
        .expect("create the surviving worktree");

    let proj_x = workspace.project_key_for_name("proj-x").expect("seeded project");
    let proj_y = workspace.project_key_for_name("proj-y").expect("seeded project");
    let seeded: [(&ProjectKey, &str, bool); 4] = [
        // A git thread whose worktree is gone: the defect.
        (&proj_x, "stranded", true),
        // Its sibling whose worktree stands.
        (&proj_x, "present", true),
        // Runs in the project root, so it has no worktree to lose -
        // even though the project path IS a repo with a `.git`.
        (&proj_x, "rooted", false),
        // Says it runs in a worktree, in a project with no `.git`
        // anywhere. The row decides, not the disk.
        (&proj_y, "ghostworktree", true),
    ];
    for (key, label, is_git) in seeded {
        workspace
            .record_thread_row(
                key,
                label,
                &format!("{label}-uuid"),
                "c",
                None,
                None,
                false,
                crate::threads::ThreadTree { is_git_repo: is_git, cwd: None },
                None,
                None,
            )
            .expect("seed the row this wave re-spawns");
    }
    // A row whose spawn never got an id. The wave re-spawns it FRESH,
    // which runs in the project root and passes `--worktree`, so
    // claude creates the worktree itself and there is nothing missing
    // for it to fail on.
    let guard = workspace.db.lock();
    crate::store::sessions::put(
        guard.as_ref().expect("db installed"),
        &crate::store::sessions::SessionRecord {
            org: "TestOrg".to_owned(),
            project: "proj-x".to_owned(),
            label: "unstarted".to_owned(),
            session_id: None,
            charter: Some("c".to_owned()),
            kick: None,
            resume_kick: None,
            interactive: Some(false),
            seat_state: None,
            is_git_repo: Some(true),
            mcp_families: None,
            cwd: None,
            engine: None,
        },
    )
    .expect("seed the id-less row");
    drop(guard);
    (proj_x, proj_y, repo, plain)
}

/// A thread whose worktree is gone is re-spawned on every boot and
/// fails every time, forever. The wave skips it, and only it.
#[test]
fn boot_respawn_skips_a_row_whose_worktree_is_gone() {
    let (workspace, _rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    let db_dir = tempfile::tempdir().expect("db dir");
    workspace.install_db_for_test(
        crate::store::Db::open(&db_dir.path().join("db.redb")).expect("open db"),
    );
    let (proj_x, proj_y, _repo, _plain) = seed_worktree_fixture(&workspace);

    for key in [&proj_x, &proj_y] {
        // The wave reads the rows the store holds, not a hand-made
        // shape, so this also pins that the row carries the flag.
        let rows = workspace.thread_rows_for_project(key);
        workspace.dispatch_thread_respawns(&orchestrator_slot(), key, &rows, false);
    }

    let spawned: Vec<String> = workspace
        .drain_test_dispatch_buffer()
        .into_iter()
        .map(|cmd| match cmd {
            Command::SpawnThread { label, .. } => label,
            other => panic!("expected SpawnThread, got {other:?}"),
        })
        .collect();
    assert!(
        !spawned.contains(&"stranded".to_owned()),
        "a thread whose worktree is gone must not be re-spawned - the spawn cannot \
             enter its cwd and would fail on every boot forever; spawned {spawned:?}",
    );
    assert!(
        !spawned.contains(&"ghostworktree".to_owned()),
        "the skip must follow the row's recorded gitness, not a `.git` on disk: \
             this row says worktree and the project path has no repo; spawned {spawned:?}",
    );
    assert!(
        spawned.contains(&"present".to_owned()),
        "a thread whose worktree stands must still re-spawn; spawned {spawned:?}",
    );
    assert!(
        spawned.contains(&"rooted".to_owned()),
        "a thread whose row says it runs in the project root must still re-spawn, \
             even though that project holds a `.git`; spawned {spawned:?}",
    );
    assert!(
        spawned.contains(&"unstarted".to_owned()),
        "a row with no stored id re-spawns FRESH and creates its own worktree, so \
             the missing one must not strand it; spawned {spawned:?}",
    );

    // Skipping is not deleting. The row is the only handle on the
    // thread, so a restored worktree is what brings it back.
    let kept = |key: &ProjectKey| -> Vec<String> {
        workspace.thread_rows_for_project(key).into_iter().map(|r| r.label).collect()
    };
    assert!(
        kept(&proj_x).contains(&"stranded".to_owned())
            && kept(&proj_y).contains(&"ghostworktree".to_owned()),
        "a skipped row must stay in the store, or the restore path this promises is \
             gone; kept {:?} / {:?}",
        kept(&proj_x),
        kept(&proj_y),
    );
}

/// The launchpad renders every persisted thread row, so a row the
/// wave skips would still be offered as a thread - which is the
/// visible half of the same defect. It must not reach the pane.
///
/// Only the skips are asserted here. Both sites call
/// `thread_row_can_start`, so an over-skip regression fails the boot
/// wave's test above; what this one pins is that this site calls the
/// predicate at all.
#[test]
fn launchpad_does_not_offer_a_row_whose_worktree_is_gone() {
    let (workspace, _rx) = Workspace::testing_stub();
    let db_dir = tempfile::tempdir().expect("db dir");
    workspace.install_db_for_test(
        crate::store::Db::open(&db_dir.path().join("db.redb")).expect("open db"),
    );
    let (proj_x, _proj_y, _repo, _plain) = seed_worktree_fixture(&workspace);

    let offered = workspace.thread_labels_by_project();
    let labels = offered.get(&proj_x).cloned().unwrap_or_default();
    assert!(
        !labels.contains(&"stranded".to_owned()),
        "a thread whose worktree is gone must not be offered by the launchpad; \
             offered {labels:?}",
    );
    assert!(
        !labels.contains(&"ghostworktree".to_owned()),
        "the launchpad must read the row's gitness, not the project's filesystem; \
             offered {labels:?}",
    );
}

/// A label the reserved-label migration minted keeps a pre-cut thread's
/// history; it is not a thread the boot wave may restart or the launchpad
/// may offer. Both readers answer from the same row projection, so both
/// are asserted here.
#[test]
fn a_migrated_legacy_label_is_not_a_startable_thread() {
    let (workspace, _rx) = Workspace::testing_stub();
    let db_dir = tempfile::tempdir().expect("db dir");
    workspace.install_db_for_test(
        crate::store::Db::open(&db_dir.path().join("db.redb")).expect("open db"),
    );
    let project_root = tempfile::tempdir().expect("project root");
    workspace
        .seed_test_project("proj-x", project_root.path().to_str().expect("the temp path is utf8"));
    let project_key = workspace.project_key_for_name("proj-x").expect("seeded project");
    workspace.seed_test_thread_row(&project_key, "kept");
    workspace.seed_test_thread_row(&project_key, "orchestrator-legacy-1");

    let rows: Vec<String> =
        workspace.thread_rows_for_project(&project_key).into_iter().map(|row| row.label).collect();
    assert!(rows.contains(&"kept".to_owned()), "a live row is still a thread: {rows:?}");
    assert!(
        !rows.contains(&"orchestrator-legacy-1".to_owned()),
        "a migrated label must not re-spawn: {rows:?}"
    );

    let offered = workspace.thread_labels_by_project();
    let labels = offered.get(&project_key).cloned().unwrap_or_default();
    assert!(
        labels.contains(&"kept".to_owned()),
        "the launchpad still offers live rows: {labels:?}"
    );
    assert!(
        !labels.contains(&"orchestrator-legacy-1".to_owned()),
        "the launchpad must not offer a migrated label: {labels:?}"
    );
}

/// The interactive flag rides the subprocess CLI args, so a
/// re-spawn that dropped it would take `AskUserQuestion` away from
/// a thread mid-conversation on the first forge restart - and give
/// it to one that was never meant to have it. The family selection
/// rides the same row for the same reason.
#[test]
fn dispatch_thread_respawns_carries_interactive_from_the_row() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    workspace.seed_test_project("proj-x", "/tmp/proj-x");
    let project_key = workspace.project_key_for_name("proj-x").expect("seeded project");
    let mut talkative = thread_row("talkative", None);
    talkative.interactive = Some(true);
    talkative.mcp_families = Some(vec!["cron".to_owned()]);
    let dynamic = vec![talkative, thread_row("quiet", None)];

    workspace.dispatch_thread_respawns(
        &SessionSlot::from_str_for_test("new-orchestrator"),
        &project_key,
        &dynamic,
        false,
    );

    for cmd in workspace.drain_test_dispatch_buffer() {
        let Command::SpawnThread { label, interactive, from_boot_respawn, mcp_families, .. } = cmd
        else {
            panic!("expected SpawnThread");
        };
        assert!(
            from_boot_respawn,
            "a boot re-spawn must stay exempt from the thread cap; flipping this \
                 strands persisted rows on restart with the refusal dropped unheard"
        );
        match label.as_str() {
            "talkative" => {
                assert!(interactive, "an interactive row re-spawns interactive");
                assert_eq!(
                    mcp_families,
                    Some(vec!["cron".to_owned()]),
                    "the row's family selection rides the re-spawn",
                );
            }
            "quiet" => {
                assert!(!interactive, "a non-interactive row re-spawns non-interactive");
                assert_eq!(mcp_families, None, "a row naming none re-spawns unnarrowed");
            }
            other => panic!("unexpected label {other}"),
        }
    }
}

/// Re-spawn resumes by the id the store holds: a thread whose label
/// has one resumes and takes the forge restart note as its kick; one
/// without re-delivers its stored kick.
#[test]
fn dispatch_thread_respawns_kicks_only_what_was_working() {
    use crate::store::sessions::SeatState;

    let (workspace, project_key, _dir) = stub_with_thread_store();
    workspace.enable_test_dispatch_intercept();
    let mut dynamic = vec![
        thread_row("reviewer", Some("original kick")),
        thread_row("scratch", Some("start scratch")),
        thread_row("idle", None),
        thread_row("parked", Some("never delivered")),
    ];
    // The reviewer was working when forge stopped; the parked thread
    // was not, so its resume must deliver nothing.
    dynamic[0].seat_state = Some(SeatState::Working);
    dynamic[3].seat_state = Some(SeatState::Idle);
    workspace.record_session_id("TestOrg", "proj-x", "reviewer", "reviewer-uuid");
    workspace.record_session_id("TestOrg", "proj-x", "parked", "parked-uuid");

    workspace.dispatch_thread_respawns(
        &SessionSlot::from_str_for_test("new-orchestrator"),
        &project_key,
        &dynamic,
        false,
    );

    let dispatched = workspace.drain_test_dispatch_buffer();
    assert_eq!(dispatched.len(), 4, "one SpawnThread per persisted dynamic thread");
    for cmd in dispatched {
        let Command::SpawnThread {
            label,
            charter,
            resume_existing,
            kick,
            spawned_by,
            project_key: pk,
            ..
        } = cmd
        else {
            panic!("expected SpawnThread");
        };
        assert_eq!(
            spawned_by,
            SessionSlot::from_str_for_test("new-orchestrator"),
            "re-parented to the current orchestrator's slot",
        );
        assert_eq!(pk, project_key);
        assert_eq!(charter, format!("dynamic charter for {label}"), "charter from the DB row");
        match label.as_str() {
            "reviewer" => {
                assert_eq!(
                    resume_existing.as_deref(),
                    Some("reviewer-uuid"),
                    "a stored id resumes"
                );
                assert_eq!(
                    kick.as_deref(),
                    Some(DYNAMIC_THREAD_RESTART_NOTE),
                    "resume delivers the forge restart note, not the stored kick",
                );
            }
            "scratch" => {
                assert!(resume_existing.is_none(), "no stored id -> fresh");
                assert_eq!(
                    kick.as_deref(),
                    Some("start scratch"),
                    "fresh re-delivers the stored kick"
                );
            }
            "idle" => {
                assert!(resume_existing.is_none());
                assert!(kick.is_none(), "fresh with no stored kick stays kickless");
            }
            "parked" => {
                assert_eq!(resume_existing.as_deref(), Some("parked-uuid"), "a stored id resumes");
                assert!(
                    kick.is_none(),
                    "a thread that was idle when it stopped is resumed with nothing \
                         delivered; its kick stays on the row for a future fresh spawn",
                );
            }
            other => panic!("unexpected label {other}"),
        }
    }
}

/// The restart note is the first turn a resumed thread reads, and a
/// brief in its history can carry an earlier loss's clock. Pinned so the
/// note names the clock and the schedule list as the authority.
#[test]
fn the_restart_note_marks_a_briefs_timestamps_unverified() {
    assert!(
        DYNAMIC_THREAD_RESTART_NOTE.contains(
            "Whatever was in progress when the session restarted may have been interrupted and \
             is no longer tracked here; check its state and output before relying on it."
        ),
        "the note tells the resumed thread its interrupted work is no longer tracked",
    );
    assert!(
        DYNAMIC_THREAD_RESTART_NOTE.contains(
            "before relying on it. Continue where you left off; do not restart the task."
        ),
        "the generic sentence sits immediately before the continue ask",
    );
    assert!(
        DYNAMIC_THREAD_RESTART_NOTE
            .contains("Continue where you left off; do not restart the task. If the history's timestamps disagree"),
        "the note carries the continue ask before the clock and the schedules",
    );
    assert!(
        DYNAMIC_THREAD_RESTART_NOTE
            .contains("If the history's timestamps disagree with the clock and the live schedules"),
        "the note sends a resumed thread to the clock and the schedules",
    );
    assert!(
        DYNAMIC_THREAD_RESTART_NOTE.contains("believe the clock and the schedules"),
        "the note names which side wins, not only that they may disagree",
    );
    assert!(
        DYNAMIC_THREAD_RESTART_NOTE.contains("still do the concrete asks"),
        "the note keeps the brief's asks, which are usually right",
    );
}

/// The orchestrator restart note is the first turn a boot-resumed orchestrator reads.
/// Pinned so it sends the orchestrator to the handoff and the board before it
/// acts, keeps the history conditional (a refused resume falls back to
/// a fresh one), warns that a message sent before the restart may have
/// been lost, and goes to the clock over a stale history.
#[test]
fn the_orchestrator_restart_note_names_the_handoff_the_board_and_the_clock() {
    assert!(ORCHESTRATOR_RESTART_NOTE.contains("forge restarted"), "the note says what happened");
    assert!(
        ORCHESTRATOR_RESTART_NOTE.contains("handoff.md` in the project's memory directory"),
        "the note names where the handoff lives, not only its filename",
    );
    assert!(
        ORCHESTRATOR_RESTART_NOTE.contains("task board before acting"),
        "the note sends the orchestrator to the board before it acts",
    );
    assert!(
        ORCHESTRATOR_RESTART_NOTE.contains("they say what was in flight"),
        "the note names the handoff and the board as the source, not the history",
    );
    assert!(
        ORCHESTRATOR_RESTART_NOTE
            .contains("Continue that work and do not restart what is finished"),
        "the note tells the orchestrator to carry on and not redo finished work",
    );
    assert!(
        ORCHESTRATOR_RESTART_NOTE.contains("treat it as the record of this seat's last run"),
        "a history that IS present is named as this seat's own record",
    );
    assert!(
        ORCHESTRATOR_RESTART_NOTE.contains("If a prior conversation is in the history above"),
        "the history is conditional, so the note stays true over a fresh fallback",
    );
    assert!(
        ORCHESTRATOR_RESTART_NOTE.contains(
            "Whatever was in progress when the session restarted may have been interrupted and \
             is no longer tracked here; check its state and output before relying on it."
        ),
        "the note says why the seat is reading it and what the interruption may have left \
             half-done",
    );
    assert!(
        ORCHESTRATOR_RESTART_NOTE.contains(
            "Anything you sent before the restart may not have arrived; confirm it did \
                 before relying on it"
        ),
        "the note warns that an outbound message may have died with the restart",
    );
    assert!(
        ORCHESTRATOR_RESTART_NOTE.contains(
            "before relying on it. Anything you sent before the restart may not have arrived; \
                 confirm it did before relying on it. If the history's timestamps disagree"
        ),
        "the note carries the message warning before the clock and the schedules",
    );
    assert!(
        ORCHESTRATOR_RESTART_NOTE.contains(
            "If the history's timestamps disagree with the clock and the live schedules, \
                 believe the clock and the schedules"
        ),
        "the note names the whole condition and which side wins",
    );
}

/// A row carrying its own `resume_kick` takes that text on resume
/// instead of the generic restart note. The fresh-spawn path is
/// untouched by it: no stored id still means the stored kick.
#[test]
fn dispatch_thread_respawns_prefers_the_rows_resume_kick() {
    let (workspace, project_key, _dir) = stub_with_thread_store();
    workspace.enable_test_dispatch_intercept();
    let mut steward = thread_row("steward", Some("original kick"));
    steward.resume_kick = Some("Re-read the taste notes, then drain both queues.".to_owned());
    // Working when forge stopped, so its resume is the one that gets a
    // kick; the row's own `resume_kick` is preferred to the generic note.
    steward.seat_state = Some(crate::store::sessions::SeatState::Working);
    let mut fresh = thread_row("fresh", Some("original kick"));
    fresh.resume_kick = Some("never delivered: this one has no stored id".to_owned());
    let dynamic = vec![steward, fresh];
    workspace.record_session_id("TestOrg", "proj-x", "steward", "steward-uuid");

    workspace.dispatch_thread_respawns(
        &SessionSlot::from_str_for_test("new-orchestrator"),
        &project_key,
        &dynamic,
        false,
    );

    let dispatched = workspace.drain_test_dispatch_buffer();
    assert_eq!(dispatched.len(), 2);
    for cmd in dispatched {
        let Command::SpawnThread { label, kick, .. } = cmd else {
            panic!("expected SpawnThread");
        };
        match label.as_str() {
            "steward" => assert_eq!(
                kick.as_deref(),
                Some("Re-read the taste notes, then drain both queues."),
                "a resuming thread with its own resume_kick gets that, not the generic note",
            ),
            "fresh" => assert_eq!(
                kick.as_deref(),
                Some("original kick"),
                "a fresh re-spawn still takes the stored kick",
            ),
            other => panic!("unexpected label {other}"),
        }
    }
}

/// A persisted thread re-spawns on orchestrator reconnect, carrying the
/// row's own charter.
#[test]
fn catalog_scan_respawns_persisted_thread() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let dir = tempfile::tempdir().expect("tempdir");
    workspace
        .install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    let project_path = dir.path().join("catalog-scan-respawn");
    std::fs::create_dir_all(&project_path).expect("create the project dir");
    workspace.seed_test_project("data-modules", &project_path.to_string_lossy());
    let project_key = workspace.project_key_for_name("data-modules").expect("seeded project");
    workspace
        .record_thread_row(
            &project_key,
            "scratch",
            "scratch-test-id",
            "resume the scratch task",
            Some("go"),
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            None,
        )
        .expect("seed the persisted thread this test re-spawns");
    workspace.enable_test_dispatch_intercept();

    // No tokio runtime in a plain #[test] -> the sync fallback path.
    workspace.respawn_threads_for_orchestrator(
        &SessionSlot::from_str_for_test("orchestrator-uuid"),
        project_key,
        false,
    );

    let dispatched = workspace.drain_test_dispatch_buffer();
    let spawns: Vec<&Command> =
        dispatched.iter().filter(|c| matches!(c, Command::SpawnThread { .. })).collect();
    assert_eq!(spawns.len(), 1, "the persisted thread re-spawns on orchestrator reconnect");
    if let Command::SpawnThread { label, charter, .. } = spawns[0] {
        assert_eq!(label, "scratch");
        assert_eq!(charter, "resume the scratch task", "charter comes from the DB row");
    }
}

/// A dynamic thread whose row was deleted (despawn / close) does NOT
/// re-spawn on the next orchestrator reconnect.
#[test]
fn catalog_scan_skips_deleted_dynamic_thread() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let dir = tempfile::tempdir().expect("tempdir");
    workspace
        .install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    workspace.seed_test_project("data-modules", "/tmp/catalog-scan-deleted");
    let project_key = workspace.project_key_for_name("data-modules").expect("seeded project");
    // Expect rather than discard: a silent write failure would leave
    // nothing to delete and the negative assertion would hold for the
    // wrong reason.
    workspace
        .record_thread_row(
            &project_key,
            "scratch",
            "scratch-test-id",
            "c",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            None,
        )
        .expect("write the row this test then deletes");
    workspace.delete_thread_row(&project_key, "scratch").expect("delete the row");
    workspace.enable_test_dispatch_intercept();

    workspace.respawn_threads_for_orchestrator(
        &SessionSlot::from_str_for_test("orchestrator-uuid"),
        project_key,
        false,
    );

    let dispatched = workspace.drain_test_dispatch_buffer();
    assert!(
        dispatched.iter().all(|c| !matches!(c, Command::SpawnThread { .. })),
        "a deleted dynamic thread must not re-spawn",
    );
}

/// The id the fixture writes into the label's transcript, which is not
/// the id its row holds: an assertion on a resolved id says which of
/// the two answered.
const TRANSCRIPT_ONLY_ID: &str = "660e8400-e29b-41d4-a716-4466554400aa";

/// Two fixed seconds for a test that reads the newest transcript:
/// the later one has to be the test's own write whatever the clock's
/// granularity is.
const TRANSCRIPT_OLDER_SECS: u64 = 1_700_000_000;
const TRANSCRIPT_NEWER_SECS: u64 = 1_700_000_001;

/// Boot a real workspace over a one-project forge.toml and give the
/// `steward` label both of the pointers a session can be found by: the
/// row, which the boot wave reads and which answers the MCP resume
/// while it is there, and a tagged transcript in the project root's
/// directory, which the MCP resume falls back to once the row is gone.
/// The project is not a git repo, so the thread runs in the project
/// root. Returns the workspace plus the project's key and path, and
/// the id the row holds.
///
/// Both tempdirs must outlive the caller.
fn resumable_thread_fixture(
    project: &tempfile::TempDir,
    cfg: &tempfile::TempDir,
) -> (Arc<Workspace>, crate::target::ProjectKey, PathBuf, String) {
    let project_path = project.path().to_string_lossy().replace('\\', "/");
    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &[("demo", &project_path, None)],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );

    // The id the store holds for the label is what the re-spawn wave
    // resumes onto, so the fixture writes that row.
    let session_id = "550e8400-e29b-41d4-a716-446655440099";
    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let view = ws.list_projects().into_iter().find(|v| v.name == "demo").expect("project");
    ws.record_thread_row(
        &view.key,
        "steward",
        session_id,
        "mind the queues",
        None,
        None,
        false,
        // `demo` is not a git repo, so the thread runs in the project
        // root and has no worktree the wave must find.
        crate::threads::ThreadTree { is_git_repo: false, cwd: None },
        None,
        None,
    )
    .expect("the row the re-spawn wave resumes onto");
    write_tagged_transcript(cfg, &view.path, TRANSCRIPT_ONLY_ID, "steward");
    ws.enable_test_dispatch_intercept();
    (ws, view.key.clone(), view.path.clone(), session_id.to_owned())
}

/// Poll the intercept buffer until a SpawnThread lands or the
/// deadline passes; the dispatch happens in a spawned task after an
/// async catalog scan.
async fn await_spawn_thread(ws: &Arc<Workspace>) -> Vec<Command> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let dispatched = ws.drain_test_dispatch_buffer();
        if dispatched.iter().any(|c| matches!(c, Command::SpawnThread { .. })) {
            return dispatched;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Vec::new()
}

/// The async arm: under a runtime the wave runs off the event loop
/// and re-spawns the thread onto the id the store holds for it.
#[tokio::test]
async fn respawn_threads_resumes_a_thread_onto_its_stored_id() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, _path, session_id) = resumable_thread_fixture(&project, &cfg);

    ws.respawn_threads_for_orchestrator(&orchestrator_slot(), key, false);

    let dispatched = await_spawn_thread(&ws).await;
    let spawns: Vec<&Command> =
        dispatched.iter().filter(|c| matches!(c, Command::SpawnThread { .. })).collect();
    assert_eq!(spawns.len(), 1, "the persisted row dispatches one SpawnThread");
    let Command::SpawnThread { label, resume_existing, .. } = spawns[0] else {
        panic!("expected SpawnThread");
    };
    assert_eq!(label, "steward");
    assert_eq!(
        resume_existing.as_deref(),
        Some(session_id.as_str()),
        "the wave resumes the thread onto the id the store holds",
    );
}

/// A despawn must still stop the revival. The transcript outlives the
/// despawn, so a boot wave that went looking for labels on disk would
/// bring back a thread the user closed.
#[tokio::test]
async fn a_despawned_labels_transcript_revives_nothing_at_boot() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, _path, _session_id) = resumable_thread_fixture(&project, &cfg);
    assert!(
        ws.delete_thread_row(&key, "steward").expect("delete the row"),
        "fixture precondition: the despawn took the row",
    );

    ws.respawn_threads_for_orchestrator(&orchestrator_slot(), key, false);

    let dispatched = await_spawn_thread(&ws).await;
    assert!(
        dispatched.iter().all(|c| !matches!(c, Command::SpawnThread { .. })),
        "the tagged transcript the despawn left is not a reason to bring the thread back",
    );
}

/// The MCP path is the only one orchestrators spawn through; its
/// `from_boot_respawn` must stay false or the cap silently stops
/// governing exactly the spawns the cap exists for.
#[tokio::test]
async fn mcp_spawn_carries_from_boot_respawn_false() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, _path, _session_id) = resumable_thread_fixture(&project, &cfg);
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    // The intercept swallows the command and holds its reply sender,
    // so the facade's await only resolves once the buffer is
    // drained below - which is also where the assertion target
    // comes from.
    let spawner = tokio::spawn(async move {
        let _ = facade
            .spawn_thread(
                &orchestrator_slot(),
                "reviewer".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                false,
                None,
                None,
                // A stated engine, so the dispatch below proves the
                // facade hands it on: this call is the only production
                // link between the tool's argument and the launch.
                Some(forge_agent::client::Engine::Forge),
            )
            .await;
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let (from_boot_respawn, engine) = loop {
        let drained = ws.drain_test_dispatch_buffer();
        if let Some(found) = drained.iter().find_map(|cmd| match cmd {
            Command::SpawnThread { from_boot_respawn, engine, .. } => {
                Some((*from_boot_respawn, *engine))
            }
            _ => None,
        }) {
            break found;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the MCP spawn never dispatched a SpawnThread"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    spawner.await.expect("facade task joins");
    assert!(!from_boot_respawn, "the MCP path is cap-governed, never boot-exempt");
    assert_eq!(
        engine,
        Some(forge_agent::client::Engine::Forge),
        "the facade hands the launch the engine the tool stated",
    );
}

/// The MCP resume-spawn resolves the label's prior session and
/// threads it into `Command::SpawnThread.resume_existing` - the exact
/// argument the boot re-spawn path fills. The row answers while it is
/// there, so the id it holds is the one that arrives, not the one in
/// the label's transcript.
#[tokio::test]
async fn mcp_spawn_with_resume_session_threads_the_resolved_session() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, path, session_id) = resumable_thread_fixture(&project, &cfg);
    write_tagged_transcript(&cfg, &path, &session_id, "steward");
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let resume_existing = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, resume_existing, .. } if label == "steward" => {
            Some(resume_existing.clone())
        }
        _ => None,
    })
    .await
    .expect("the resume spawn dispatched");
    // The drain above dropped the command's reply sender, so the
    // facade's await resolves to a DispatchFailed we do not assert on.
    let _ = spawner.await.expect("facade task joins");

    assert_eq!(
        resume_existing.as_deref(),
        Some(session_id.as_str()),
        "the facade resumes the id the store holds for the label"
    );
}

/// A `resume_session` spawn for a label with nothing to resume starts
/// a new session rather than refusing: the caller asked for old
/// context and has to be told it did not get it, but a fresh thread
/// is usually what it wanted anyway.
#[tokio::test]
async fn mcp_spawn_resume_without_prior_session_starts_fresh() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, worktree) = git_thread_fixture(&project, &cfg, "never-used");
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "never-used".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let resume_existing = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, resume_existing, .. } if label == "never-used" => {
            Some(resume_existing.clone())
        }
        _ => None,
    })
    .await
    .expect("a label with no prior session still spawns");
    let _ = spawner.await.expect("facade task joins");

    assert!(resume_existing.is_none(), "there was nothing to resume, so the session is fresh");
    assert!(
        worktree.exists(),
        "the worktree the ensure minted is the directory the fresh session runs in",
    );
}

/// D1: a `resume_session` whose row names a session with no transcript on
/// disk fails before anything is spawned - no dispatch, no entry, no
/// worktree - names the fresh-spawn route, and does not fall back to
/// another tagged transcript in the same directory.
#[tokio::test]
async fn a_recorded_session_with_no_transcript_refuses_the_resume() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    let stored_id = "550e8400-e29b-41d4-a716-446655440099";
    let _store = seed_stored_session(&ws, "steward", stored_id);
    ws.enable_test_dispatch_intercept();
    std::fs::create_dir_all(&worktree).expect("worktree dir");
    let expected_transcript =
        thread_transcript_dir(&cfg, &worktree).join(format!("{stored_id}.jsonl"));
    write_tagged_transcript(&cfg, &worktree, "660e8400-e29b-41d4-a716-4466554400aa", "steward");
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let err = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        facade.spawn_thread(
            &orchestrator_slot(),
            "steward".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        ),
    )
    .await
    .expect("a refusal returns instead of dispatching and waiting for a reply")
    .expect_err("a resume whose recorded session has no transcript is refused");
    assert_eq!(
        err,
        crate::mcp::threads::facade::ThreadSpawnError::NothingToResume {
            label: "steward".to_owned(),
            session_id: stored_id.to_owned(),
            transcript_path: Some(expected_transcript.display().to_string()),
        },
        "the refusal names the label, the row's session and the transcript path it checked",
    );
    let message = err.message();
    for clause in ["steward", stored_id, "no transcript", "spawn without resume_session"] {
        assert!(message.contains(clause), "the refusal states '{clause}': {message}");
    }
    assert!(
        message.contains(&format!("{stored_id}.jsonl")),
        "the refusal names the transcript path it checked: {message}",
    );
    assert!(ws.drain_test_dispatch_buffer().is_empty(), "the refused resume dispatched nothing");
    assert!(ws.list_live_threads(&key).is_empty(), "the refused resume added no entry");
    assert!(!worktree.exists(), "the refused resume left no worktree behind");

    // The control: with the row's own transcript on disk the same call
    // dispatches the resume onto that session.
    std::fs::create_dir_all(&worktree).expect("worktree dir");
    write_tagged_transcript(&cfg, &worktree, stored_id, "steward");
    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let Command::SpawnThread { resume_existing, return_to, .. } =
        take_dispatched_spawn_thread(&ws).await
    else {
        panic!("expected the resume to dispatch a SpawnThread");
    };
    assert_eq!(
        resume_existing.as_deref(),
        Some(stored_id),
        "with its transcript present the row's session is resumed",
    );
    return_to
        .expect("a dispatch off the workspace's own bus carries a reply channel")
        .send(Ok(ThreadSpawnReply {
            session_id: stored_id.to_owned(),
            tag: forge_primitives::thread_tag("steward"),
            mcp_families: None,
            rate_limited_account: None,
            durability_warning: None,
            worktree: None,
            session_choice: SessionChoice::Resumed,
        }))
        .expect("the facade is awaiting its reply");
    let reply = spawner.await.expect("facade task joins").expect("the resume is not an error");
    assert_eq!(reply.session_choice, SessionChoice::Resumed, "the reply reports the resume");
}

/// A stored session id the transcript path guard rejects (`..` names no
/// file under the project's transcripts dir) still refuses the resume
/// without a path to name: `NothingToResume` carries `transcript_path:
/// None`, and its message takes the no-path arm.
#[tokio::test]
async fn a_recorded_session_id_the_path_guard_rejects_refuses_without_a_path() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    let stored_id = "..";
    let _store = seed_stored_session(&ws, "steward", stored_id);
    ws.enable_test_dispatch_intercept();
    std::fs::create_dir_all(&worktree).expect("worktree dir");
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let err = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        facade.spawn_thread(
            &orchestrator_slot(),
            "steward".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        ),
    )
    .await
    .expect("a refusal returns instead of dispatching and waiting for a reply")
    .expect_err("a resume whose stored id names no transcript is refused");
    assert_eq!(
        err,
        crate::mcp::threads::facade::ThreadSpawnError::NothingToResume {
            label: "steward".to_owned(),
            session_id: stored_id.to_owned(),
            transcript_path: None,
        },
        "the rejected id carries no transcript path to name",
    );
    let message = err.message();
    for clause in ["steward", "session .. named", "no transcript", "spawn without resume_session"] {
        assert!(message.contains(clause), "the refusal states '{clause}': {message}");
    }
    assert!(
        !message.contains("has no transcript at "),
        "the refusal takes the no-path arm, naming no file: {message}",
    );
    assert!(ws.drain_test_dispatch_buffer().is_empty(), "the refused resume dispatched nothing");
    assert!(ws.list_live_threads(&key).is_empty(), "the refused resume added no entry");
    assert!(!worktree.exists(), "the refused resume left no worktree behind");
}

/// T11: the heal's spawn skips the no-transcript refusal, so a dead seat
/// comes back exactly as it did before that check: a row whose session
/// never wrote a transcript still dispatches a resume.
#[tokio::test]
async fn the_heal_resume_skips_the_transcript_refusal() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, _worktree) = git_thread_fixture(&project, &cfg, "steward");
    let stored_id = "550e8400-e29b-41d4-a716-446655440099";
    let _store = seed_stored_session(&ws, "steward", stored_id);
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread_for_heal(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let resume_existing = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, resume_existing, .. } if label == "steward" => {
            Some(resume_existing.clone())
        }
        _ => None,
    })
    .await
    .expect("the heal's resume dispatches despite the missing transcript");
    assert_eq!(
        resume_existing.as_deref(),
        Some(stored_id),
        "the heal resumes the row's session with no transcript check",
    );
    spawner.abort();
}

/// The heal's resume does not stat the transcript at all: an unreadable
/// transcript directory is a lookup failure for an ordinary spawn, but the
/// heal keeps dispatching the resume so its retry loop receives the
/// engine's missing-transcript failure as before.
#[tokio::test]
async fn the_heal_resume_does_not_stat_the_transcript_directory() {
    use std::os::unix::fs::PermissionsExt as _;

    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    let stored_id = "550e8400-e29b-41d4-a716-446655440099";
    let _store = seed_stored_session(&ws, "steward", stored_id);
    let worktree_str = worktree.to_string_lossy().replace('\\', "/");
    run_git_in(
        project.path(),
        &["worktree", "add", "-q", "-b", "worktree-steward", worktree_str.as_str()],
    );
    let dir = thread_transcript_dir(&cfg, &worktree);
    std::fs::create_dir_all(&dir).expect("transcript dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread_for_heal(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let resume_existing = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, resume_existing, .. } if label == "steward" => {
            Some(resume_existing.clone())
        }
        _ => None,
    })
    .await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod back");
    spawner.abort();
    assert_eq!(
        resume_existing.expect("the heal dispatches despite the unreadable transcript directory"),
        Some(stored_id.to_owned()),
        "the heal resumes the row's session without statting its transcript",
    );
}

/// A one-commit git repo as the project plus a workspace booted over
/// a one-project forge.toml naming it. Returns the workspace, the
/// project's key, and the label's worktree path (not created).
fn git_thread_fixture(
    project: &tempfile::TempDir,
    cfg: &tempfile::TempDir,
    label: &str,
) -> (Arc<Workspace>, crate::target::ProjectKey, PathBuf) {
    let project_path = project.path().to_string_lossy().replace('\\', "/");
    git_repo_at(project.path());
    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &[("demo", &project_path, None)],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );

    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let key =
        ws.list_projects().into_iter().find(|v| v.name == "demo").expect("project").key.clone();
    let worktree = project.path().join(".claude").join("worktrees").join(label);
    (ws, key, worktree)
}

/// Initialise a committed one-file git repo at `dir`.
fn git_repo_at(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).expect("repo dir");
    run_git_in(dir, &["init", "-q"]);
    run_git_in(dir, &["config", "user.email", "t@example.com"]);
    run_git_in(dir, &["config", "user.name", "Test"]);
    run_git_in(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("README.md"), "seed").expect("write seed");
    run_git_in(dir, &["add", "."]);
    run_git_in(dir, &["commit", "-q", "-m", "init"]);
}

/// A canonicalised one-commit git repo at `holder/main`.
fn git_main_checkout(holder: &std::path::Path) -> PathBuf {
    let main = holder.join("main");
    git_repo_at(&main);
    std::fs::canonicalize(&main).expect("canonical main")
}

/// Boot a workspace over a config dir naming `projects` (name, path)
/// under `TestOrg` with one `acct-a` account, over a store in its own
/// tempdir. The returned dirs keep the config and the store alive.
fn projects_workspace(
    projects: &[(&str, &std::path::Path)],
) -> (tempfile::TempDir, tempfile::TempDir, Arc<Workspace>) {
    let cfg = tempfile::tempdir().expect("cfg");
    let paths: Vec<(&str, String)> =
        projects.iter().map(|(name, path)| (*name, path.display().to_string())).collect();
    let rows: Vec<(&str, &str, Option<&str>)> =
        paths.iter().map(|(name, path)| (*name, path.as_str(), None)).collect();
    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &rows,
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let store = tempfile::tempdir().expect("store dir");
    ws.install_db_for_test(crate::store::Db::open(&store.path().join("db.redb")).expect("open db"));
    (cfg, store, ws)
}

/// The regression this change exists for: a despawn deletes the
/// store row, and the row used to be the only pointer to the session
/// the label resumes onto. The transcript survives the despawn.
#[tokio::test]
async fn a_despawned_label_resolves_from_its_transcripts() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    std::fs::create_dir_all(&worktree).expect("worktree dir");
    write_tagged_transcript(&cfg, &worktree, "aaaa", "steward");
    let _store = seed_stored_session(&ws, "steward", "bbbb");
    assert!(
        ws.delete_thread_row(&key, "steward").expect("delete the row"),
        "fixture precondition: the despawn took the row the label used to be found by",
    );

    let found = ws
        .resolve_thread_resume_session("TestOrg", "demo", &worktree, "steward", true)
        .expect("lookup");
    assert_eq!(
        found,
        ResumeTarget::Found { session_id: "aaaa".to_owned(), restamp: true },
        "the label resolves to its newest transcript, which is what a despawn leaves behind; \
             a pre-field row is flagged for stamping",
    );
}

/// The row is authoritative while it exists: a thread already
/// registered opens from it even where the directory holds a newer
/// tagged session. The transcripts are the recovery path for a row
/// that is gone, not the primary.
#[tokio::test]
async fn a_registered_labels_row_wins_over_its_transcripts() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    std::fs::create_dir_all(&worktree).expect("worktree dir");
    write_tagged_transcript(&cfg, &worktree, "bbbb", "steward");
    write_tagged_transcript(&cfg, &worktree, "aaaa", "steward");
    let _store = seed_stored_session(&ws, "steward", "bbbb");

    let found = ws
        .resolve_thread_resume_session("TestOrg", "demo", &worktree, "steward", true)
        .expect("lookup");
    assert_eq!(
        found,
        ResumeTarget::Found { session_id: "bbbb".to_owned(), restamp: false },
        "the row the label is registered under is what it opens as",
    );
}

/// A directory that is there but cannot be read is a failure, not an
/// absence: a caller told to start fresh would be told a resume
/// happened on an answer the lookup never gave.
#[tokio::test]
async fn an_unreadable_transcript_directory_is_a_failure_not_an_absence() {
    use std::os::unix::fs::PermissionsExt as _;

    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    std::fs::create_dir_all(&worktree).expect("worktree dir");
    write_tagged_transcript(&cfg, &worktree, "aaaa", "steward");
    let dir = thread_transcript_dir(&cfg, &worktree);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let found = ws.resolve_thread_resume_session("TestOrg", "demo", &worktree, "steward", true);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod back");

    let error = found.expect_err("a directory that cannot be read is not an absence");
    assert!(
        error.to_string().contains(&dir.to_string_lossy().to_string()),
        "the failure names the directory it could not read: {error}",
    );
}

/// D1: a stored row whose transcript directory cannot be read is a lookup
/// failure, not "nothing to resume": the resume is refused with
/// `ResumeLookupFailed` naming the path it could not read, never the
/// fresh-spawn refusal, and nothing is dispatched.
#[tokio::test]
async fn a_stored_rows_unreadable_transcript_directory_is_a_lookup_failure() {
    use std::os::unix::fs::PermissionsExt as _;

    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    let stored_id = "550e8400-e29b-41d4-a716-446655440099";
    let _store = seed_stored_session(&ws, "steward", stored_id);
    std::fs::create_dir_all(&worktree).expect("worktree dir");
    write_tagged_transcript(&cfg, &worktree, stored_id, "steward");
    let dir = thread_transcript_dir(&cfg, &worktree);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let err = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        facade.spawn_thread(
            &orchestrator_slot(),
            "steward".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        ),
    )
    .await
    .expect("a failed lookup returns instead of dispatching and waiting for a reply")
    .expect_err("an unreadable transcript directory is a lookup failure");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod back");

    match err {
        crate::mcp::threads::facade::ThreadSpawnError::ResumeLookupFailed { message, .. } => {
            assert!(
                message.contains(&dir.to_string_lossy().to_string()),
                "the failure names the transcript directory it could not read: {message}",
            );
        }
        other => panic!(
            "an unreadable transcript directory is a lookup failure, not a refusal: {other:?}"
        ),
    }
    assert!(ws.drain_test_dispatch_buffer().is_empty(), "a failed lookup dispatches nothing");
}

/// Write a `forge:thread:<label>` tagged transcript under the storage
/// key of `run_dir` - a worktree, or a project root for a thread with
/// no worktree of its own - computed while that directory exists, the
/// way claude names the directory at session time.
fn write_tagged_transcript(
    cfg: &tempfile::TempDir,
    run_dir: &std::path::Path,
    session_id: &str,
    label: &str,
) {
    let worktree_str = run_dir.to_string_lossy().replace('\\', "/");
    let jsonl_dir = thread_transcript_dir(cfg, run_dir);
    std::fs::create_dir_all(&jsonl_dir).expect("jsonl dir");
    std::fs::write(
        jsonl_dir.join(format!("{session_id}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{worktree_str}\",\"message\":{{\"content\":\"hi\"}}}}\n\
                 {{\"type\":\"tag\",\"tag\":\"forge:thread:{label}\"}}\n"
        ),
    )
    .expect("write tagged jsonl");
}

/// Pin a transcript's mtime to a fixed second, so a test that reads
/// the newest one does not depend on the clock's granularity.
fn pin_mtime(cfg: &tempfile::TempDir, run_dir: &std::path::Path, id: &str, secs: u64) {
    let path = thread_transcript_dir(cfg, run_dir).join(format!("{id}.jsonl"));
    let file = std::fs::File::options().write(true).open(&path).expect("open the transcript");
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .expect("pin the transcript's mtime");
}

/// The config-dir directory claude writes `run_dir`'s sessions in.
fn thread_transcript_dir(cfg: &tempfile::TempDir, run_dir: &std::path::Path) -> PathBuf {
    let run_dir_str = run_dir.to_string_lossy().replace('\\', "/");
    let storage_key = forge_userdata::catalog::scan::project_key_for_directory(Some(&run_dir_str));
    forge_sdk::projects_dir_for(cfg.path()).join(storage_key)
}

/// The attach case is the data-loss guard on a path that still
/// refuses: the branch predates the spawn and holds the thread's only
/// copy of its commits, so the rollback removes the worktree it
/// created and spares the branch.
#[tokio::test]
async fn mcp_resume_lookup_failure_keeps_a_pre_existing_branch() {
    use std::os::unix::fs::PermissionsExt as _;

    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    let worktree_str = worktree.to_string_lossy().replace('\\', "/");
    run_git_in(
        project.path(),
        &["worktree", "add", "-q", "-b", "worktree-steward", worktree_str.as_str()],
    );
    std::fs::write(worktree.join("work.txt"), "a thread committed here").expect("write work");
    run_git_in(&worktree, &["add", "."]);
    run_git_in(&worktree, &["commit", "-q", "-m", "real work"]);
    write_tagged_transcript(&cfg, &worktree, "550e8400-e29b-41d4-a716-446655440099", "steward");
    let transcripts = thread_transcript_dir(&cfg, &worktree);
    std::fs::set_permissions(&transcripts, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    run_git_in(project.path(), &["worktree", "remove", "--force", worktree_str.as_str()]);
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    // The timeout is the assertion for the other direction: a lookup
    // failure that dispatched instead of returning would sit here
    // waiting on a reply nobody sends, which times out the test
    // rather than failing it with this message.
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        facade.spawn_thread(
            &orchestrator_slot(),
            "steward".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        ),
    )
    .await
    .expect("a failed lookup returns; it does not dispatch and wait on a reply")
    .expect_err("the label's transcript directory cannot be read");
    std::fs::set_permissions(&transcripts, std::fs::Permissions::from_mode(0o755))
        .expect("chmod back");

    assert!(
        matches!(err, crate::mcp::threads::facade::ThreadSpawnError::ResumeLookupFailed { .. }),
        "an unreadable lookup is reported as a failure, got {err:?}",
    );
    assert!(
        ws.drain_test_dispatch_buffer().iter().all(|c| !matches!(c, Command::SpawnThread { .. })),
        "a failed lookup spawns nothing",
    );
    assert!(!worktree.exists(), "the attached worktree is rolled back");
    assert!(
        forge_env::worktree::branch_ref_exists(project.path(), "worktree-steward"),
        "the pre-existing branch and its commits survive the refusal"
    );
}

/// A refusal from the shared guard (label already live) arrives
/// after dispatch, so the rollback rides the reply path: the
/// worktree the ensure step minted is removed and its branch reaped.
#[tokio::test]
async fn mcp_label_live_refusal_rolls_back_a_minted_worktree() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    let worktree_str = worktree.to_string_lossy().replace('\\', "/");
    run_git_in(
        project.path(),
        &["worktree", "add", "-q", "-b", "worktree-steward", worktree_str.as_str()],
    );
    write_tagged_transcript(&cfg, &worktree, "550e8400-e29b-41d4-a716-446655440099", "steward");
    run_git_in(project.path(), &["worktree", "remove", "--force", worktree_str.as_str()]);
    run_git_in(project.path(), &["branch", "-D", "worktree-steward"]);
    let _store = seed_stored_session(&ws, "steward", "550e8400-e29b-41d4-a716-446655440099");
    // No dispatch intercept: the label-live refusal must come from
    // the real shared core, which fires before any subprocess spawn.
    ws.insert_live_thread(&key, thread_entry("steward"));
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let err = facade
        .spawn_thread(
            &orchestrator_slot(),
            "steward".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        )
        .await
        .expect_err("the label is already live");
    let crate::mcp::threads::facade::ThreadSpawnError::DispatchFailed { message } = err else {
        panic!("the label-live refusal classifies as DispatchFailed, got {err:?}");
    };
    assert!(message.contains("already live"), "the refusal is the label guard: {message}");
    assert!(!worktree.exists(), "the minted worktree is rolled back");
    assert!(
        !forge_env::worktree::branch_ref_exists(project.path(), "worktree-steward"),
        "the minted branch is reaped"
    );
}

/// A `resume_session: true` on a label that is already live is refused as
/// "already live", as it was before the transcript check: the running
/// thread may not have written its transcript yet, and that must not turn
/// the refusal into "nothing to resume".
#[tokio::test]
async fn a_resume_on_a_live_label_refuses_already_live_before_the_transcript_check() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, _worktree) = git_thread_fixture(&project, &cfg, "steward");
    let stored_id = "550e8400-e29b-41d4-a716-446655440099";
    let _store = seed_stored_session(&ws, "steward", stored_id);
    ws.insert_live_thread(&key, thread_entry("steward"));
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let err = facade
        .spawn_thread(
            &orchestrator_slot(),
            "steward".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        )
        .await
        .expect_err("a live label refuses the resume");
    let message = err.message();
    assert!(
        message.contains("already live"),
        "the live label's refusal survives the transcript check: {message}"
    );
    assert!(
        !message.contains("no transcript"),
        "the refusal is the label guard, not the missing transcript: {message}"
    );
}

/// When the recreation itself cannot happen (the label's branch is
/// checked out in a second worktree, so `git worktree add` refuses),
/// the orchestrator gets WorktreeCreationFailed and nothing dispatches - a
/// log-and-continue mutation here would fall through to a scan the
/// missing worktree makes misleading.
#[tokio::test]
async fn mcp_resume_spawn_surfaces_a_failed_worktree_recreation() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    run_git_in(project.path(), &["worktree", "add", "-q", "-b", "worktree-steward", "elsewhere"]);
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let err = facade
        .spawn_thread(
            &orchestrator_slot(),
            "steward".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        )
        .await
        .expect_err("git cannot check the branch out in a second worktree");
    assert!(
        matches!(err, crate::mcp::threads::facade::ThreadSpawnError::WorktreeCreationFailed { .. }),
        "the recreation failure surfaces typed, got {err:?}"
    );
    assert!(
        ws.drain_test_dispatch_buffer().iter().all(|c| !matches!(c, Command::SpawnThread { .. })),
        "the failed recreation stops the spawn before dispatch"
    );
    assert!(!worktree.exists(), "the refused add left no worktree behind");
}

/// The motivating shape: a git thread despawned (worktree removed),
/// then re-spawned with `resume_session`. The facade recreates the
/// worktree before dispatch, because the transcript lives under the
/// worktree's storage key and the resumed subprocess needs that cwd.
///
/// The project is reached through a symlink so the two spellings of
/// its worktree path can never agree by accident: the transcript's
/// dir was named from the real spelling (existing at write time, so
/// canonicalised), while a scan that runs without the worktree falls
/// back to the forge.toml spelling. Recreating before the scan is
/// what makes the two keys meet; reverted, this test fails on every
/// platform rather than only where the tempdir root is itself a
/// symlink.
#[tokio::test]
async fn mcp_resume_spawn_recreates_a_despawned_worktree() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    git_repo_at(project.path());

    let via_link = project.path().join("via-link");
    std::os::unix::fs::symlink(project.path(), &via_link).expect("symlink project root");
    let project_path = via_link.to_string_lossy().replace('\\', "/");
    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &[("demo", &project_path, None)],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );

    let session_id = "550e8400-e29b-41d4-a716-446655440099".to_owned();
    let worktree = project.path().join(".claude").join("worktrees").join("steward");
    let worktree_str = worktree.to_string_lossy().replace('\\', "/");
    run_git_in(
        project.path(),
        &["worktree", "add", "-q", "-b", "worktree-steward", worktree_str.as_str()],
    );
    // The transcript lives under the worktree's storage key in the
    // config dir's projects tree, so it survives the worktree removal.
    let storage_key = forge_userdata::catalog::scan::project_key_for_directory(Some(&worktree_str));
    let jsonl_dir = forge_sdk::projects_dir_for(cfg.path()).join(&storage_key);
    std::fs::create_dir_all(&jsonl_dir).expect("jsonl dir");
    std::fs::write(
        jsonl_dir.join(format!("{session_id}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{worktree_str}\",\"message\":{{\"content\":\"hi\"}}}}\n\
                 {{\"type\":\"tag\",\"tag\":\"forge:thread:steward\"}}\n"
        ),
    )
    .expect("write tagged jsonl");
    // Despawn: remove the worktree the way a clean despawn does.
    run_git_in(project.path(), &["worktree", "remove", "--force", worktree_str.as_str()]);
    assert!(!worktree.exists(), "fixture precondition: the worktree is gone");

    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let _store = seed_stored_session(&ws, "steward", &session_id);
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let resume_existing = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, resume_existing, .. } if label == "steward" => {
            Some(resume_existing.clone())
        }
        _ => None,
    })
    .await
    .expect("the resume spawn dispatched");
    // Same as above: the drain dropped the reply sender, so the
    // facade's own result is not the assertion target here.
    let _ = spawner.await.expect("facade task joins");

    assert!(worktree.exists(), "the facade recreated the worktree the despawn removed");
    assert_eq!(resume_existing.as_deref(), Some(session_id.as_str()));
}

/// A resume on a project that is itself a linked worktree: its
/// threads' worktrees live under the MAIN checkout (#2460), so the
/// ensure's repo is the main checkout. A leftover directory there is
/// cleared through that root; composing the project path refuses it as
/// outside the project's own `.claude/worktrees` and fails the resume.
#[tokio::test]
async fn mcp_resume_clears_a_leftover_under_the_main_checkout_for_a_linked_project() {
    let main = tempfile::tempdir().expect("main dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    git_repo_at(main.path());
    let main_root = std::fs::canonicalize(main.path()).expect("canonical main");

    let holder = tempfile::tempdir().expect("holder");
    let linked = holder.path().join("linked");
    let linked_str = linked.to_string_lossy().replace('\\', "/");
    run_git_in(&main_root, &["worktree", "add", "-q", "-b", "linked-project", &linked_str]);

    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &[("demo", &linked_str, None)],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );

    let session_id = "550e8400-e29b-41d4-a716-446655440098".to_owned();
    let worktree = main_root.join(".claude").join("worktrees").join("steward");
    let worktree_str = worktree.to_string_lossy().replace('\\', "/");
    run_git_in(&main_root, &["worktree", "add", "-q", "-b", "worktree-steward", &worktree_str]);
    // The transcript lives under the worktree's storage key in the
    // config dir's projects tree, so it survives the worktree removal.
    let storage_key = forge_userdata::catalog::scan::project_key_for_directory(Some(&worktree_str));
    let jsonl_dir = forge_sdk::projects_dir_for(cfg.path()).join(&storage_key);
    std::fs::create_dir_all(&jsonl_dir).expect("jsonl dir");
    std::fs::write(
        jsonl_dir.join(format!("{session_id}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{worktree_str}\",\"message\":{{\"content\":\"hi\"}}}}\n\
                 {{\"type\":\"tag\",\"tag\":\"forge:thread:steward\"}}\n"
        ),
    )
    .expect("write tagged jsonl");
    // The leftover a failed resume path meets: the registration is
    // gone and an empty directory stands where the worktree was.
    run_git_in(&main_root, &["worktree", "remove", "--force", &worktree_str]);
    std::fs::create_dir_all(&worktree).expect("empty leftover");
    assert!(!worktree.join(".git").exists(), "fixture precondition: no registration left");

    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let _store = seed_stored_session(&ws, "steward", &session_id);
    // The thread's own row names the composed path; the collision
    // check must not read that as another project's claim.
    ws.record_thread_row(
        &ws.list_projects().into_iter().next().expect("project").key,
        "steward",
        &session_id,
        "charter",
        None,
        None,
        false,
        crate::threads::ThreadTree { is_git_repo: true, cwd: None },
        None,
        None,
    )
    .expect("record the thread's own row");
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let resume_existing = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, resume_existing, .. } if label == "steward" => {
            Some(resume_existing.clone())
        }
        _ => None,
    })
    .await
    .expect("the resume spawn dispatched");
    let _ = spawner.await.expect("facade task joins");

    assert!(
        worktree.join(".git").is_file(),
        "the ensure cleared the leftover under the main checkout and rebuilt a worktree there",
    );
    assert!(
        !linked.join(".claude").join("worktrees").join("steward").exists(),
        "nothing is composed under the project path",
    );
    assert_eq!(resume_existing.as_deref(), Some(session_id.as_str()));
}

/// A resume never touches another project's worktree: the refusal comes
/// before the ensure (which can clear a deregistered leftover, rewrite
/// a link and record ownership) and before the transcript lookup (which
/// would adopt that project's conversation). A durable row claims the
/// tree even with no live entry, after a restart.
#[tokio::test]
async fn mcp_resume_refuses_a_worktree_another_project_holds() {
    let holder = tempfile::tempdir().expect("holder");
    let main = git_main_checkout(holder.path());
    let linked_a = holder.path().join("proj-a");
    let linked_b = holder.path().join("proj-b");
    run_git_in(&main, &["worktree", "add", "-q", "-b", "proj-a", linked_a.to_str().expect("utf8")]);
    run_git_in(&main, &["worktree", "add", "-q", "-b", "proj-b", linked_b.to_str().expect("utf8")]);
    let (_cfg, _store, ws) = projects_workspace(&[("proj-a", &linked_a), ("proj-b", &linked_b)]);
    let key_of =
        |name: &str| ws.list_projects().into_iter().find(|v| v.name == name).expect("project").key;
    let session_id = "550e8400-e29b-41d4-a716-446655440085";
    ws.record_thread_row(
        &key_of("proj-b"),
        "shared",
        session_id,
        "charter",
        None,
        None,
        false,
        crate::threads::ThreadTree { is_git_repo: true, cwd: None },
        None,
        None,
    )
    .expect("record proj-b's row");

    let shared = main.join(".claude").join("worktrees").join("shared");
    std::fs::create_dir_all(shared.parent().expect("worktrees root")).expect("mkdir");
    run_git_in(
        &main,
        &["worktree", "add", "-q", "-b", "worktree-shared", shared.to_str().expect("utf8")],
    );
    // proj-a's thread holds the tree, first as a live seat...
    let entry = crate::threads::ThreadEntry {
        label: "shared".to_owned(),
        charter: "test".to_owned(),
        slot: SessionSlot::thread("TestOrg", "proj-a", "shared"),
        session_id: Some(forge_primitives::SessionId::new(
            "550e8400-e29b-41d4-a716-446655440084".to_owned(),
        )),
        spawn_nonce: crate::threads::test_spawn_nonce(),
        status: forge_primitives::ThreadLiveness::Running,
        spawned_at: std::time::SystemTime::UNIX_EPOCH,
        spawned_by: SessionSlot::orchestrator("TestOrg", "proj-a"),
        needs_tag: false,
        is_git_repo_at_spawn: true,
        cwd: None,
        diagnostic: None,
        kick: None,
    };
    ws.insert_live_thread(&key_of("proj-a"), entry);
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    let err = facade
        .spawn_thread(
            &SessionSlot::orchestrator("TestOrg", "proj-b"),
            "shared".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        )
        .await
        .expect_err("a live holder refuses the resume");
    let crate::mcp::threads::facade::ThreadSpawnError::WorktreeCreationFailed { reason } = err
    else {
        panic!("the refusal is the worktree guard: {err:?}");
    };
    assert!(reason.contains("thread 'shared'"), "it names the holder: {reason}");
    assert!(reason.contains("proj-a"), "and its project: {reason}");
    assert!(
        !main.join(".git").join("forge-worktrees").exists(),
        "the refused resume never reached the ensure",
    );

    // ...then only as a durable row: after a restart, before proj-a's
    // orchestrator connects, the row still claims the tree.
    ws.remove_latest_thread(&key_of("proj-a"), "shared");
    ws.record_thread_row(
        &key_of("proj-a"),
        "shared",
        "550e8400-e29b-41d4-a716-446655440084",
        "charter",
        None,
        None,
        false,
        crate::threads::ThreadTree { is_git_repo: true, cwd: None },
        None,
        None,
    )
    .expect("record proj-a's row");
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    let err = facade
        .spawn_thread(
            &SessionSlot::orchestrator("TestOrg", "proj-b"),
            "shared".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        )
        .await
        .expect_err("the durable row refuses the resume");
    let crate::mcp::threads::facade::ThreadSpawnError::WorktreeCreationFailed { reason } = err
    else {
        panic!("the refusal is the worktree guard: {err:?}");
    };
    assert!(reason.contains("proj-a"), "the durable row still names its project: {reason}");
    assert!(
        !main.join(".git").join("forge-worktrees").exists(),
        "and nothing was ensured against the other project's tree",
    );
    assert!(shared.exists(), "the other project's tree is untouched");

    // ...and the same tree mid-rollback is a transient refusal rather than
    // a shared-worktree conflict: the discard claim says to retry once the
    // rollback finishes, with none of the permanent suffixes.
    let proj_a = key_of("proj-a");
    let guard = ws
        .claim_worktree(&shared, &proj_a, "shared", crate::workspace::WorktreeOp::Spawn)
        .expect("proj-a's rollback claims the shared tree");
    assert!(
        ws.begin_worktree_discard(Some(&guard), &proj_a, "shared"),
        "precondition: the spawn claim turns into the discard claim",
    );
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    let err = facade
        .spawn_thread(
            &SessionSlot::orchestrator("TestOrg", "proj-b"),
            "shared".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        )
        .await
        .expect_err("a discard claim refuses the resume");
    let crate::mcp::threads::facade::ThreadSpawnError::DispatchFailed { message } = err else {
        panic!("a transient refusal is a dispatch failure: {err:?}");
    };
    assert!(
        message.contains("is being removed after a refused spawn"),
        "the refusal names the rollback: {message}",
    );
    assert!(message.contains("retry once the rollback finishes"), "and the retry: {message}");
    assert!(
        !message.contains("spawn under a different label")
            && !message.contains("remove it by hand"),
        "and carries neither permanent suffix: {message}",
    );
    assert!(shared.exists(), "the tree the rollback is removing is still untouched");
    drop(guard);
}

/// A fresh spawn refused by a refused-spawn rollback's discard claim gets
/// the transient refusal from the core handler, not the shared-worktree
/// conflict, and the classifier keeps it a dispatch failure even though
/// the sentence embeds the worktree path.
#[tokio::test]
async fn mcp_fresh_spawn_reports_a_transient_discard_claim_as_dispatch_failed() {
    let holder = tempfile::tempdir().expect("holder");
    let main = git_main_checkout(holder.path());
    let linked_a = holder.path().join("proj-a");
    let linked_b = holder.path().join("proj-b");
    run_git_in(&main, &["worktree", "add", "-q", "-b", "proj-a", linked_a.to_str().expect("utf8")]);
    run_git_in(&main, &["worktree", "add", "-q", "-b", "proj-b", linked_b.to_str().expect("utf8")]);
    let (_cfg, _store, ws) = projects_workspace(&[("proj-a", &linked_a), ("proj-b", &linked_b)]);
    let proj_a = ws.list_projects().into_iter().find(|v| v.name == "proj-a").expect("project").key;
    let shared = main.join(".claude").join("worktrees").join("shared");
    std::fs::create_dir_all(shared.parent().expect("worktrees root")).expect("mkdir");
    let guard = ws
        .claim_worktree(&shared, &proj_a, "shared", crate::workspace::WorktreeOp::Spawn)
        .expect("proj-a's rollback claims the shared tree");
    assert!(
        ws.begin_worktree_discard(Some(&guard), &proj_a, "shared"),
        "precondition: the spawn claim turns into the discard claim",
    );
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    let err = facade
        .spawn_thread(
            &SessionSlot::orchestrator("TestOrg", "proj-b"),
            "shared".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            false,
            None,
            None,
            None,
        )
        .await
        .expect_err("a discard claim refuses the fresh spawn");
    let crate::mcp::threads::facade::ThreadSpawnError::DispatchFailed { message } = err else {
        panic!("a transient refusal is a dispatch failure: {err:?}");
    };
    assert!(
        message.contains("is being removed after a refused spawn"),
        "the refusal names the rollback: {message}",
    );
    assert!(message.contains("retry once the rollback finishes"), "and the retry: {message}");
    assert!(
        !message.contains("spawn under a different label")
            && !message.contains("remove it by hand"),
        "and carries neither permanent suffix: {message}",
    );
    drop(guard);
}

/// A resume in one project never adopts another project's conversation:
/// both compose the same worktree directory, and a Projects-pane close
/// deletes the row but leaves the tree and its tagged transcript. The
/// tag's project field is what tells them apart.
#[tokio::test]
async fn mcp_resume_does_not_adopt_another_projects_session() {
    let holder = tempfile::tempdir().expect("holder");
    let main = git_main_checkout(holder.path());
    let linked_a = holder.path().join("proj-a");
    let linked_b = holder.path().join("proj-b");
    run_git_in(&main, &["worktree", "add", "-q", "-b", "proj-a", linked_a.to_str().expect("utf8")]);
    run_git_in(&main, &["worktree", "add", "-q", "-b", "proj-b", linked_b.to_str().expect("utf8")]);
    let (cfg, _store, ws) = projects_workspace(&[("proj-a", &linked_a), ("proj-b", &linked_b)]);

    // The tree both projects compose, left behind by proj-a's closed
    // thread: its row is gone, the tree and its transcript are not.
    let shared = main.join(".claude").join("worktrees").join("shared");
    std::fs::create_dir_all(shared.parent().expect("worktrees root")).expect("mkdir");
    run_git_in(
        &main,
        &["worktree", "add", "-q", "-b", "worktree-shared", shared.to_str().expect("utf8")],
    );
    let shared_str = shared.to_string_lossy().replace('\\', "/");
    let key = forge_userdata::catalog::scan::project_key_for_directory(Some(&shared_str));
    let jsonl_dir = forge_sdk::projects_dir_for(cfg.path()).join(key);
    std::fs::create_dir_all(&jsonl_dir).expect("jsonl dir");
    let theirs = "550e8400-e29b-41d4-a716-446655440080";
    std::fs::write(
        jsonl_dir.join(format!("{theirs}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{shared_str}\"}}\n\
                 {{\"type\":\"tag\",\"tag\":\"forge:thread:shared\",\
                 \"project\":\"TestOrg/proj-a\"}}\n"
        ),
    )
    .expect("write proj-a's tagged transcript");

    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &SessionSlot::orchestrator("TestOrg", "proj-b"),
                "shared".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let resumed = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, resume_existing, .. } if label == "shared" => {
            Some(resume_existing.clone())
        }
        _ => None,
    })
    .await
    .expect("the resume spawn dispatched");
    let _ = spawner.await.expect("facade task joins");
    assert_eq!(resumed, None, "proj-b must not adopt proj-a's session from the shared directory");

    // The proxy: proj-b's own tagged transcript IS adopted.
    let mine = "550e8400-e29b-41d4-a716-446655440081";
    std::fs::write(
        jsonl_dir.join(format!("{mine}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{shared_str}\"}}\n\
                 {{\"type\":\"tag\",\"tag\":\"forge:thread:shared\",\
                 \"project\":\"TestOrg/proj-b\"}}\n"
        ),
    )
    .expect("write proj-b's tagged transcript");
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &SessionSlot::orchestrator("TestOrg", "proj-b"),
                "shared".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let resumed = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, resume_existing, .. } if label == "shared" => {
            Some(resume_existing.clone())
        }
        _ => None,
    })
    .await
    .expect("the resume spawn dispatched");
    let _ = spawner.await.expect("facade task joins");
    assert_eq!(resumed.as_deref(), Some(mine), "proj-b's own tagged session is the one resumed");
}

/// A pre-field tag row is adopted once and stamped by that adoption:
/// the second project's resume skips it, and a later unstamped row in
/// a directory two projects compose is refused as ambiguous instead
/// of being handed to either.
#[tokio::test]
async fn a_pre_field_transcript_is_adopted_once_and_stamped() {
    let holder = tempfile::tempdir().expect("holder");
    let main = git_main_checkout(holder.path());
    let linked_a = holder.path().join("proj-a");
    let linked_b = holder.path().join("proj-b");
    run_git_in(&main, &["worktree", "add", "-q", "-b", "proj-a", linked_a.to_str().expect("utf8")]);
    run_git_in(&main, &["worktree", "add", "-q", "-b", "proj-b", linked_b.to_str().expect("utf8")]);
    let (cfg, _store, ws) = projects_workspace(&[("proj-a", &linked_a)]);

    let shared = main.join(".claude").join("worktrees").join("shared");
    std::fs::create_dir_all(shared.parent().expect("worktrees root")).expect("mkdir");
    run_git_in(
        &main,
        &["worktree", "add", "-q", "-b", "worktree-shared", shared.to_str().expect("utf8")],
    );
    let shared_str = shared.to_string_lossy().replace('\\', "/");
    let key = forge_userdata::catalog::scan::project_key_for_directory(Some(&shared_str));
    let jsonl_dir = forge_sdk::projects_dir_for(cfg.path()).join(key);
    std::fs::create_dir_all(&jsonl_dir).expect("jsonl dir");
    let theirs = "550e8400-e29b-41d4-a716-446655440082";
    let unstamped = format!(
        "{{\"type\":\"user\",\"cwd\":\"{shared_str}\"}}\n\
             {{\"type\":\"tag\",\"tag\":\"forge:thread:shared\"}}\n"
    );
    std::fs::write(jsonl_dir.join(format!("{theirs}.jsonl")), &unstamped)
        .expect("write the pre-field transcript");

    let resume_as = |project: &'static str| {
        let ws = Arc::clone(&ws);
        async move {
            ws.enable_test_dispatch_intercept();
            let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
            let spawner = tokio::spawn(async move {
                facade
                    .spawn_thread(
                        &SessionSlot::orchestrator("TestOrg", project),
                        "shared".to_owned(),
                        "charter".to_owned(),
                        None,
                        None,
                        false,
                        true,
                        None,
                        None,
                        None,
                    )
                    .await
            });
            let resumed = poll_spawn_thread_field(&ws, |cmd| match cmd {
                Command::SpawnThread { label, resume_existing, .. } if label == "shared" => {
                    Some(resume_existing.clone())
                }
                _ => None,
            })
            .await;
            let _ = spawner.await.expect("facade task joins");
            resumed
        }
    };

    // One project composes the directory, so the pre-field row is
    // adopted - and stamped by that adoption.
    let resumed = resume_as("proj-a").await.expect("dispatched");
    assert_eq!(resumed.as_deref(), Some(theirs), "the pre-field row is adopted once");
    let body = std::fs::read_to_string(jsonl_dir.join(format!("{theirs}.jsonl")))
        .expect("read the stamped transcript");
    assert!(
        body.contains("\"project\":\"TestOrg/proj-a\""),
        "the adoption stamped the row: {body:?}",
    );

    // A second project composing the same directory now sees the
    // stamped row as proj-a's and starts fresh.
    ws.seed_test_project("proj-b", &linked_b.to_string_lossy());
    let resumed = resume_as("proj-b").await.expect("dispatched");
    assert_eq!(resumed, None, "the stamped row is not the second project's to adopt");

    // An unstamped row in the now-shared directory is ambiguous: the
    // resume is refused rather than handed to either project.
    let newer = "550e8400-e29b-41d4-a716-446655440083";
    std::fs::write(jsonl_dir.join(format!("{newer}.jsonl")), &unstamped)
        .expect("write another pre-field transcript");
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &SessionSlot::orchestrator("TestOrg", "proj-b"),
                "shared".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    // A refusal returns without dispatching; a dispatch would block
    // on the intercept, so the timeout is the fail-fast guard.
    let err = tokio::time::timeout(std::time::Duration::from_secs(5), spawner)
        .await
        .expect("the refusal returns without dispatching")
        .expect("facade task joins")
        .expect_err("an ambiguous pre-field row is refused");
    let crate::mcp::threads::facade::ThreadSpawnError::ResumeLookupFailed { message, .. } = err
    else {
        panic!("the refusal is the lookup: {err:?}");
    };
    assert!(message.contains("predates project tags"), "the refusal says why: {message}");
}

/// A stamp that fails after the ensure undoes the worktree it minted,
/// so a refused adoption strands neither worktree nor branch.
#[tokio::test]
async fn a_failed_stamp_discards_the_worktree_the_resume_minted() {
    let holder = tempfile::tempdir().expect("holder");
    let main = git_main_checkout(holder.path());
    let (cfg, _store, ws) = projects_workspace(&[("demo", &main)]);

    let shared = main.join(".claude").join("worktrees").join("shared");
    let shared_str = shared.to_string_lossy().replace('\\', "/");
    let key = forge_userdata::catalog::scan::project_key_for_directory(Some(&shared_str));
    let jsonl_dir = forge_sdk::projects_dir_for(cfg.path()).join(key);
    std::fs::create_dir_all(&jsonl_dir).expect("jsonl dir");
    let theirs = "550e8400-e29b-41d4-a716-446655440084";
    let transcript = jsonl_dir.join(format!("{theirs}.jsonl"));
    std::fs::write(
        &transcript,
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{shared_str}\"}}\n\
                 {{\"type\":\"tag\",\"tag\":\"forge:thread:shared\"}}\n"
        ),
    )
    .expect("write the pre-field transcript");
    let mut perms = std::fs::metadata(&transcript).expect("stat").permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&transcript, perms).expect("make the transcript read-only");

    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        facade.spawn_thread(
            &SessionSlot::orchestrator("TestOrg", "demo"),
            "shared".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            None,
            None,
        ),
    )
    .await
    .expect("the refused spawn returns")
    .expect_err("a transcript that cannot be stamped refuses the resume");
    let crate::mcp::threads::facade::ThreadSpawnError::DispatchFailed { message } = err else {
        panic!("the refusal is the stamp: {err:?}");
    };
    assert!(
        message.contains("stamping the adopted transcript's project failed"),
        "the refusal names the stamp: {message}",
    );
    assert!(!shared.exists(), "the ensure's worktree was discarded with the refusal");
}

/// The transcript lookup keys a directory by its sanitised path, so
/// two non-git projects at `a-b` and `a/b` read the same transcripts.
/// A pre-field tag there is not known to be either project's, so both
/// refuse it instead of the first adopter taking the other's
/// conversation.
#[tokio::test]
async fn colliding_transcript_keys_refuse_a_pre_field_adoption_in_both_projects() {
    let holder = tempfile::tempdir().expect("holder");
    let a_dir = holder.path().join("a-b");
    let b_dir = holder.path().join("a").join("b");
    std::fs::create_dir_all(&a_dir).expect("a-b dir");
    std::fs::create_dir_all(&b_dir).expect("a/b dir");
    let (cfg, _store, ws) = projects_workspace(&[("proj-a", &a_dir), ("proj-b", &b_dir)]);

    let a_key =
        forge_userdata::catalog::scan::project_key_for_directory(Some(&a_dir.to_string_lossy()));
    let b_key =
        forge_userdata::catalog::scan::project_key_for_directory(Some(&b_dir.to_string_lossy()));
    assert_eq!(a_key, b_key, "the fixture's two roots sanitise to one transcript key");
    let jsonl_dir = forge_sdk::projects_dir_for(cfg.path()).join(&a_key);
    std::fs::create_dir_all(&jsonl_dir).expect("jsonl dir");
    let theirs = "550e8400-e29b-41d4-a716-446655440090";
    std::fs::write(
        jsonl_dir.join(format!("{theirs}.jsonl")),
        "{\"type\":\"user\",\"cwd\":\"/somewhere\"}\n\
             {\"type\":\"tag\",\"tag\":\"forge:thread:shared\"}\n",
    )
    .expect("write the pre-field transcript");

    let resume = |project: &'static str| {
        let ws = Arc::clone(&ws);
        async move {
            let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                facade.spawn_thread(
                    &SessionSlot::orchestrator("TestOrg", project),
                    "shared".to_owned(),
                    "charter".to_owned(),
                    None,
                    None,
                    false,
                    true,
                    None,
                    None,
                    None,
                ),
            )
            .await
            .expect("the spawn returns")
        }
    };

    for project in ["proj-a", "proj-b"] {
        let err = match resume(project).await {
            Ok(reply) => panic!("{project} adopted the colliding transcript: {reply:?}"),
            Err(err) => err,
        };
        let crate::mcp::threads::facade::ThreadSpawnError::ResumeLookupFailed { message, .. } = err
        else {
            panic!("{project}'s refusal is the lookup: {err:?}");
        };
        assert!(
            message.contains("predates project tags"),
            "{project} refuses the ambiguous row: {message}",
        );
    }
}

/// Two git projects whose composed thread trees sanitise to one key
/// (`a-b` and `a/b`) read the same transcripts, so a pre-field tag
/// there is ambiguous and both refuse it.
#[tokio::test]
async fn colliding_worktree_keys_refuse_a_pre_field_adoption_in_both_git_projects() {
    let holder = tempfile::tempdir().expect("holder");
    let a_dir = holder.path().join("a-b");
    let b_dir = holder.path().join("a").join("b");
    for dir in [&a_dir, &b_dir] {
        git_repo_at(dir);
    }
    let a_dir = std::fs::canonicalize(&a_dir).expect("canonical a-b");
    let b_dir = std::fs::canonicalize(&b_dir).expect("canonical a/b");
    let (cfg, _store, ws) = projects_workspace(&[("proj-a", &a_dir), ("proj-b", &b_dir)]);

    let a_run = a_dir.join(".claude").join("worktrees").join("shared");
    let b_run = b_dir.join(".claude").join("worktrees").join("shared");
    let a_key =
        forge_userdata::catalog::scan::project_key_for_directory(Some(&a_run.to_string_lossy()));
    let b_key =
        forge_userdata::catalog::scan::project_key_for_directory(Some(&b_run.to_string_lossy()));
    assert_eq!(a_key, b_key, "the composed worktrees sanitise to one transcript key");
    let jsonl_dir = forge_sdk::projects_dir_for(cfg.path()).join(&a_key);
    std::fs::create_dir_all(&jsonl_dir).expect("jsonl dir");
    let theirs = "550e8400-e29b-41d4-a716-446655440091";
    std::fs::write(
        jsonl_dir.join(format!("{theirs}.jsonl")),
        "{\"type\":\"user\",\"cwd\":\"/somewhere\"}\n\
             {\"type\":\"tag\",\"tag\":\"forge:thread:shared\"}\n",
    )
    .expect("write the pre-field transcript");

    let resume = |project: &'static str| {
        let ws = Arc::clone(&ws);
        async move {
            let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
            tokio::time::timeout(
                std::time::Duration::from_secs(15),
                facade.spawn_thread(
                    &SessionSlot::orchestrator("TestOrg", project),
                    "shared".to_owned(),
                    "charter".to_owned(),
                    None,
                    None,
                    false,
                    true,
                    None,
                    None,
                    None,
                ),
            )
            .await
            .expect("the spawn returns")
        }
    };

    for project in ["proj-a", "proj-b"] {
        let err = match resume(project).await {
            Ok(reply) => panic!("{project} adopted the colliding transcript: {reply:?}"),
            Err(err) => err,
        };
        let crate::mcp::threads::facade::ThreadSpawnError::ResumeLookupFailed { message, .. } = err
        else {
            panic!("{project}'s refusal is the lookup: {err:?}");
        };
        assert!(
            message.contains("predates project tags"),
            "{project} refuses the ambiguous row: {message}",
        );
    }
}

/// A git project whose checkout path collides with a non-git
/// project's root does not read that root's transcripts: its thread
/// runs under `.claude/worktrees`, so it is not counted as composing
/// the directory.
#[tokio::test]
async fn a_colliding_git_checkout_is_not_counted_as_composing() {
    let holder = tempfile::tempdir().expect("holder");
    let a_dir = holder.path().join("a-b");
    let b_dir = holder.path().join("a").join("b");
    std::fs::create_dir_all(&a_dir).expect("a-b dir");
    std::fs::create_dir_all(&b_dir).expect("a/b dir");
    run_git_in(&b_dir, &["init", "-q"]);
    let a_dir = std::fs::canonicalize(&a_dir).expect("canonical a-b");
    let b_dir = std::fs::canonicalize(&b_dir).expect("canonical a/b");
    let cfg = tempfile::tempdir().expect("cfg");
    let a_path = a_dir.display().to_string();
    let b_path = b_dir.display().to_string();
    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &[("proj-a", &a_path, None), ("proj-b", &b_path, None)],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let store = tempfile::tempdir().expect("store dir");
    ws.install_db_for_test(crate::store::Db::open(&store.path().join("db.redb")).expect("open db"));

    assert_eq!(
        ws.projects_composing(&a_dir, "shared"),
        vec![("TestOrg".to_owned(), "proj-a".to_owned())],
        "the git checkout that only shares the sanitised key is not counted",
    );
}

/// A thread directory that is gone still names the project whose
/// worktree it was, even when the tag row spells the root through a
/// symlink: nothing below the root exists, so nothing can be
/// canonicalised, and both sides have to resolve the same existing
/// prefix to compare equal.
#[tokio::test]
async fn a_gone_thread_dir_behind_a_symlink_still_names_its_project() {
    let holder = tempfile::tempdir().expect("holder");
    let real = holder.path().join("real");
    let project = real.join("proj");
    std::fs::create_dir_all(&project).expect("project dir");
    run_git_in(&project, &["init", "-q"]);
    let link = holder.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");

    let cfg = tempfile::tempdir().expect("cfg");
    let project_path = project.display().to_string();
    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &[("proj-a", &project_path, None)],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let store = tempfile::tempdir().expect("store dir");
    ws.install_db_for_test(crate::store::Db::open(&store.path().join("db.redb")).expect("open db"));

    let gone = link.join("proj").join(".claude/worktrees/shared");
    assert!(!gone.exists(), "the thread's tree is gone, which is the case under test");
    assert_eq!(
        ws.projects_composing(&gone, "shared"),
        vec![("TestOrg".to_owned(), "proj-a".to_owned())],
        "a gone thread dir behind a symlink names its project",
    );
}

/// The other comparison is the sanitised key, and it is built from the
/// resolved spelling: a run directory that resolves to a different path
/// from the project's thread directory but sanitises to the same key
/// still names the project.
#[tokio::test]
async fn a_sanitised_key_names_its_project_from_the_resolved_spelling() {
    let holder = tempfile::tempdir().expect("holder");
    let real = holder.path().join("real");
    let project = real.join("a-b");
    std::fs::create_dir_all(&project).expect("project dir");
    run_git_in(&project, &["init", "-q"]);
    // The run dir's existing ancestor: its last components are gone, so
    // only the prefix can be canonicalised.
    std::fs::create_dir_all(real.join("a")).expect("the run dir's existing ancestor");
    let link = holder.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");

    let cfg = tempfile::tempdir().expect("cfg");
    let project_path = project.display().to_string();
    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &[("proj-a", &project_path, None)],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let store = tempfile::tempdir().expect("store dir");
    ws.install_db_for_test(crate::store::Db::open(&store.path().join("db.redb")).expect("open db"));

    // Resolves to `real/a/b/.claude/worktrees/shared`, which sanitises to
    // the same key as the project's `real/a-b/.claude/worktrees/shared`.
    // Both paths are far under the 200-character sanitise cap, so the key
    // is the plain substitution rather than a truncated-and-hashed one.
    let gone = link.join("a/b").join(".claude/worktrees/shared");
    assert!(!gone.exists(), "the run directory is gone, which is the case under test");
    assert_eq!(
        ws.projects_composing(&gone, "shared"),
        vec![("TestOrg".to_owned(), "proj-a".to_owned())],
        "a sanitised key from the resolved spelling names its project",
    );
}

/// The mirror of the recreation case: the row says the thread runs in
/// the project root, and the project is a repo. The ensure has to read
/// the ROW, as the spawn does, or it mints a worktree the resumed
/// session will not run in and nothing will clean up.
#[tokio::test]
async fn mcp_resume_does_not_ensure_a_worktree_the_row_does_not_use() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    let session_id = "550e8400-e29b-41d4-a716-446655440099";
    let dir = tempfile::tempdir().expect("tempdir");
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
    ws.record_thread_row(
        &key,
        "steward",
        session_id,
        "charter",
        None,
        None,
        false,
        crate::threads::ThreadTree { is_git_repo: false, cwd: None },
        None,
        None,
    )
    .expect("seed the row that disagrees with the disk");
    write_tagged_transcript(&cfg, project.path(), session_id, "steward");
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, .. } if label == "steward" => Some(()),
        _ => None,
    })
    .await
    .expect("the resume spawn dispatched");
    let _ = spawner.await.expect("facade task joins");

    assert!(
        !worktree.exists(),
        "the ensure must follow the row's recorded gitness, not probe the project: \
             this row runs in the project root, so no worktree belongs here",
    );
}

/// The sequence the regression turned on: a thread spawns - the row
/// the spawn handler writes and the transcript claude writes in the
/// worktree are what it leaves behind - then it is despawned, row
/// deleted and worktree gone. The transcript is not the despawn's to
/// remove, so the label spawns again onto the session it ran under.
#[tokio::test]
async fn a_despawned_label_spawns_again_onto_its_session() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, worktree) = git_thread_fixture(&project, &cfg, "steward");
    let worktree_str = worktree.to_string_lossy().replace('\\', "/");
    let session_id = "550e8400-e29b-41d4-a716-446655440099";
    run_git_in(
        project.path(),
        &["worktree", "add", "-q", "-b", "worktree-steward", worktree_str.as_str()],
    );
    write_tagged_transcript(&cfg, &worktree, session_id, "steward");
    let _store = seed_stored_session(&ws, "steward", session_id);
    assert!(ws.delete_thread_row(&key, "steward").expect("delete the row"));
    run_git_in(project.path(), &["worktree", "remove", "--force", worktree_str.as_str()]);
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let Command::SpawnThread { resume_existing, mcp_families, return_to, .. } =
        take_dispatched_spawn_thread(&ws).await
    else {
        panic!("expected the resume to dispatch a SpawnThread");
    };
    assert_eq!(
        resume_existing.as_deref(),
        Some(session_id),
        "the label resumes the session its transcript still names",
    );
    // The row is gone (that is what the despawn did), so the spawn
    // legitimately carries no selection: every family.
    assert_eq!(mcp_families, None, "no row means no narrowing");
    // Answer the way `handle_spawn_thread` does for a resume; what
    // the assertion below reads is the facade's own mapping of it,
    // which reports a fallback for a resume that found nothing.
    return_to
        .expect("a dispatch off the workspace's own bus carries a reply channel")
        .send(Ok(ThreadSpawnReply {
            session_id: session_id.to_owned(),
            tag: forge_primitives::thread_tag("steward"),
            mcp_families: None,
            rate_limited_account: None,
            durability_warning: None,
            worktree: None,
            session_choice: SessionChoice::Resumed,
        }))
        .expect("the facade is awaiting its reply");
    let reply = spawner.await.expect("facade task joins").expect("the resume is not an error");

    assert_eq!(
        reply.session_choice,
        SessionChoice::Resumed,
        "a resume that found its session reports the resume, not a fallback",
    );
    assert!(worktree.exists(), "and lands back in the worktree the despawn removed");
}

/// A thread in a project that is not a git repo runs in the project
/// root, so its sessions live in the project's own transcript
/// directory - the one holding every session that ever ran there.
/// The label's tag is what picks its own out of that, once the row a
/// despawn deleted is gone.
#[tokio::test]
async fn a_despawned_non_git_label_spawns_again_onto_its_session() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, project_path, session_id) = resumable_thread_fixture(&project, &cfg);
    write_tagged_transcript(&cfg, &project_path, &session_id, "steward");
    // Newer, and not this label's: the directory is shared, so
    // newest-in-directory would hand the orchestrator's own work to the
    // thread.
    write_tagged_transcript(
        &cfg,
        &project_path,
        "550e8400-e29b-41d4-a716-4466554400ff",
        "orchestrator",
    );
    // The pick is by mtime, and a tie goes to the greater session id.
    // Pin the two, so "the test's is newer" is a fact of the fixture
    // rather than of the filesystem's clock granularity: on a coarse
    // one both writes land in the same tick, and the tie then hands
    // the win to the fixture's `660e...` over the test's `550e...`.
    pin_mtime(&cfg, &project_path, TRANSCRIPT_ONLY_ID, TRANSCRIPT_OLDER_SECS);
    pin_mtime(&cfg, &project_path, &session_id, TRANSCRIPT_NEWER_SECS);
    assert!(ws.delete_thread_row(&key, "steward").expect("delete the row"));
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let resumed = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { label, resume_existing, .. } if label == "steward" => {
            Some(resume_existing.clone())
        }
        _ => None,
    })
    .await
    .expect("the despawned label spawns again");
    let _ = spawner.await.expect("facade task joins");

    assert_eq!(
        resumed.as_deref(),
        Some(session_id.as_str()),
        "the label resumes its own session, not the newest one in the directory",
    );
}

/// The other half: a resume with nothing to resume starts fresh, and
/// the reply the tool renders says which happened - a caller that
/// asked for old context is never left believing it got some.
#[tokio::test]
async fn a_resume_with_nothing_to_resume_reports_a_fresh_session() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, _worktree) = git_thread_fixture(&project, &cfg, "ghost");
    // The row exists but names no id - the state a spawn leaves before
    // its first session, and the one this fallback meets. Only the
    // transcript is gone, so the resume resolves nothing; the row's own
    // engine still rides into the fresh session.
    {
        let db = ws.db.lock();
        crate::store::sessions::put(
            db.as_ref().expect("db"),
            &crate::store::sessions::SessionRecord {
                org: "TestOrg".to_owned(),
                project: "demo".to_owned(),
                label: "ghost".to_owned(),
                session_id: None,
                charter: Some("charter".to_owned()),
                kick: None,
                resume_kick: None,
                interactive: Some(false),
                seat_state: None,
                is_git_repo: Some(true),
                mcp_families: None,
                cwd: None,
                engine: Some(forge_agent::client::Engine::Forge),
            },
        )
        .expect("the thread's row");
    }
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "ghost".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });
    let Command::SpawnThread { resume_existing, engine, return_to, .. } =
        take_dispatched_spawn_thread(&ws).await
    else {
        panic!("expected the fallback to dispatch a SpawnThread");
    };
    assert!(resume_existing.is_none(), "nothing to resume, so the session is fresh");
    assert_eq!(
        engine,
        Some(forge_agent::client::Engine::Forge),
        "the row survives the missing transcript, so its engine rides into the fresh spawn",
    );
    // Answer the way `handle_spawn_thread` does for a spawn carrying
    // no `resume_existing`, which is what a fallback dispatches -
    // whatever flag the caller passed. Whether it asked to resume and
    // found nothing is known only to the facade, which restates it.
    return_to
        .expect("a dispatch off the workspace's own bus carries a reply channel")
        .send(Ok(ThreadSpawnReply {
            session_id: "fresh-session-uuid".into(),
            tag: forge_primitives::thread_tag("ghost"),
            mcp_families: None,
            rate_limited_account: None,
            durability_warning: None,
            worktree: None,
            session_choice: SessionChoice::Fresh,
        }))
        .expect("the facade is awaiting its reply");
    let reply = spawner.await.expect("facade task joins").expect("the fallback is not an error");

    assert_eq!(
        reply.session_choice,
        SessionChoice::FreshWithoutPrior,
        "a resume that found nothing reports the fallback, not a plain fresh spawn",
    );
}

/// The third outcome, one arm over from the fallback: a spawn that
/// never asked to resume reports a plain fresh session, so an orchestrator that
/// set no flag is not told a lookup found nothing.
#[tokio::test]
async fn a_spawn_without_the_flag_reports_a_plain_fresh_session() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _key, _worktree) = git_thread_fixture(&project, &cfg, "ghost");
    ws.enable_test_dispatch_intercept();
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "ghost".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                false,
                None,
                None,
                None,
            )
            .await
    });
    let Command::SpawnThread { resume_existing, return_to, .. } =
        take_dispatched_spawn_thread(&ws).await
    else {
        panic!("expected the plain spawn to dispatch a SpawnThread");
    };
    assert!(resume_existing.is_none(), "the flag was not set, so nothing is resumed");
    return_to
        .expect("a dispatch off the workspace's own bus carries a reply channel")
        .send(Ok(ThreadSpawnReply {
            session_id: "fresh-session-uuid".into(),
            tag: forge_primitives::thread_tag("ghost"),
            mcp_families: None,
            rate_limited_account: None,
            durability_warning: None,
            worktree: None,
            session_choice: SessionChoice::Fresh,
        }))
        .expect("the facade is awaiting its reply");
    let reply = spawner.await.expect("facade task joins").expect("the spawn is not an error");

    assert_eq!(
        reply.session_choice,
        SessionChoice::Fresh,
        "a spawn that never asked to resume is not a resume that found nothing",
    );
}

/// The first `SpawnThread` a facade dispatched, taken whole so the
/// test can answer its reply channel the way the spawn handler would.
async fn take_dispatched_spawn_thread(ws: &Arc<Workspace>) -> Command {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(cmd) = ws
            .drain_test_dispatch_buffer()
            .into_iter()
            .find(|c| matches!(c, Command::SpawnThread { .. }))
        {
            return cmd;
        }
        assert!(std::time::Instant::now() < deadline, "no SpawnThread was dispatched");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

fn run_git_in(dir: &std::path::Path, args: &[&str]) {
    let status =
        std::process::Command::new("git").args(args).current_dir(dir).status().expect("spawn git");
    assert!(status.success(), "git {args:?} failed in {dir:?}");
}

/// Record `id` as the store's answer for `label` in the `demo`
/// project. A resume reads the store, so a test that expects one has
/// to put the id there; `new_for_test` boots without a store, so
/// this installs one. The tempdir must outlive the caller.
fn seed_stored_session(ws: &Arc<Workspace>, label: &str, id: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
    ws.record_session_id("TestOrg", "demo", label, id);
    dir
}

/// Poll the intercept buffer until `pick` matches a SpawnThread or
/// the deadline passes; the dispatch happens inside the facade's
/// awaited dispatch and the buffer holds the command until drained.
async fn poll_spawn_thread_field<T>(
    ws: &Arc<Workspace>,
    pick: impl Fn(&Command) -> Option<T>,
) -> Option<T> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let drained = ws.drain_test_dispatch_buffer();
        let picked = drained.iter().find_map(&pick);
        if picked.is_some() {
            return picked;
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// D7: a resume that states no tree resumes the one the ROW records.
/// The subprocess has to start where the JSONL lives, and for a
/// thread the spawn pointed at another repository that is its own
/// tree - the project's path would send the resume looking under a
/// directory nothing was ever written to.
#[tokio::test]
async fn a_resume_without_a_stated_cwd_adopts_the_rows_tree() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    run_git_in(project.path(), &["init", "-q"]);
    let project_path = project.path().to_string_lossy().replace('\\', "/");
    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &[("demo", &project_path, None)],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );

    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let view = ws.list_projects().into_iter().find(|v| v.name == "demo").expect("project");
    let _store = seed_stored_session(&ws, "steward", "550e8400-e29b-41d4-a716-446655440099");
    // The tree the spawn resolved: a second repository, with the
    // worktree claude's `--worktree` would have forked there.
    let sibling = tempfile::tempdir().expect("sibling repo");
    run_git_in(sibling.path(), &["init", "-q"]);
    run_git_in(sibling.path(), &["config", "commit.gpgsign", "false"]);
    let root = std::fs::canonicalize(sibling.path()).expect("canonical sibling");
    ws.seed_test_thread_row_at(&view.key, "steward", &root.to_string_lossy(), true);
    ws.record_session_id("TestOrg", "demo", "steward", "550e8400-e29b-41d4-a716-446655440099");
    let worktree = root.join(".claude").join("worktrees").join("steward");
    run_git_in(
        &root,
        &["worktree", "add", "-q", "-b", "worktree-steward", worktree.to_str().expect("utf8")],
    );
    write_tagged_transcript(&cfg, &worktree, "550e8400-e29b-41d4-a716-446655440099", "steward");
    ws.enable_test_dispatch_intercept();

    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
    });

    let dispatched = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { cwd, .. } => Some(cwd.clone()),
        _ => None,
    })
    .await;
    assert_eq!(
        dispatched.flatten().as_deref(),
        Some(root.to_string_lossy().as_ref()),
        "the resume carries the row's tree, not the project's",
    );
    spawner.abort();
}

/// A resume that states a DIFFERENT tree than the row's is refused
/// rather than started: claude finds a conversation by the project
/// key derived from the directory it runs in, so a moved resume dies
/// "No conversation found" - the history is keyed to its tree, and a
/// thread moves trees only by being despawned and spawned fresh.
#[tokio::test]
async fn a_resume_stating_a_different_tree_is_refused() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    run_git_in(project.path(), &["init", "-q"]);
    let project_path = project.path().to_string_lossy().replace('\\', "/");
    write_forge_toml(
        cfg.path(),
        "TestOrg",
        &["acct-a"],
        "",
        &[("demo", &project_path, None)],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );

    let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
    let view = ws.list_projects().into_iter().find(|v| v.name == "demo").expect("project");
    let _store = seed_stored_session(&ws, "steward", "550e8400-e29b-41d4-a716-446655440099");
    // The row the history lives under: its own repository.
    let home_tree = tempfile::tempdir().expect("thread tree");
    run_git_in(home_tree.path(), &["init", "-q"]);
    let home_root = std::fs::canonicalize(home_tree.path()).expect("canonical home");
    ws.seed_test_thread_row_at(&view.key, "steward", &home_root.to_string_lossy(), true);
    ws.record_session_id("TestOrg", "demo", "steward", "550e8400-e29b-41d4-a716-446655440099");
    // A different tree the caller asks the resume to move to.
    let other = tempfile::tempdir().expect("other tree");
    run_git_in(other.path(), &["init", "-q"]);
    let other_root = std::fs::canonicalize(other.path()).expect("canonical other");
    ws.enable_test_dispatch_intercept();

    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);
    // The timeout is the assertion for the other direction: a
    // resume that dispatched instead of refusing would sit here
    // waiting on a reply nobody sends, which times out the test
    // rather than failing it with this message.
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        facade.spawn_thread(
            &orchestrator_slot(),
            "steward".to_owned(),
            "charter".to_owned(),
            None,
            None,
            false,
            true,
            None,
            Some(other_root.to_string_lossy().into_owned()),
            None,
        ),
    )
    .await
    .expect("the refusal answers without dispatching")
    .expect_err("a resume cannot move the thread's tree");

    let crate::mcp::threads::facade::ThreadSpawnError::DispatchFailed { message } = error else {
        panic!("the refusal is a dispatch failure");
    };
    assert!(message.contains("history"), "the refusal says why the tree cannot move: {message}");
    assert!(
        ws.drain_test_dispatch_buffer().is_empty(),
        "nothing was dispatched for a refused resume",
    );

    // The control, and the arm a guard that refused every stated tree
    // would break: a resume stating the row's OWN tree is accepted, and
    // dispatches with that tree.
    let home_worktree = home_root.join(".claude").join("worktrees").join("steward");
    std::fs::create_dir_all(&home_worktree).expect("home worktree dir");
    write_tagged_transcript(
        &cfg,
        &home_worktree,
        "550e8400-e29b-41d4-a716-446655440099",
        "steward",
    );
    let stated = home_root.to_string_lossy().into_owned();
    let spawner = tokio::spawn(async move {
        facade
            .spawn_thread(
                &orchestrator_slot(),
                "steward".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                Some(stated),
                None,
            )
            .await
    });
    let dispatched = poll_spawn_thread_field(&ws, |cmd| match cmd {
        Command::SpawnThread { cwd, .. } => Some(cwd.clone()),
        _ => None,
    })
    .await;
    assert_eq!(
        dispatched.flatten().as_deref(),
        Some(home_root.to_string_lossy().as_ref()),
        "a resume stating the tree the history lives in is accepted and carries it",
    );
    spawner.abort();
}

/// `--new`: the same fixture comes up fresh, so the thread that
/// WOULD have resumed spawns fresh. Paired with the resume test
/// deliberately - against a fixture with nothing stored both arms
/// yield None and the branch is unobservable.
#[tokio::test]
async fn force_new_spawns_fresh_the_thread_the_scan_would_have_resumed() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, key, _path, _session_id) = resumable_thread_fixture(&project, &cfg);

    ws.respawn_threads_for_orchestrator(&orchestrator_slot(), key, true);

    let dispatched = await_spawn_thread(&ws).await;
    let spawns: Vec<&Command> =
        dispatched.iter().filter(|c| matches!(c, Command::SpawnThread { .. })).collect();
    assert_eq!(spawns.len(), 1, "force_new still spawns the persisted thread");
    let Command::SpawnThread { resume_existing, .. } = spawns[0] else {
        panic!("expected SpawnThread");
    };
    assert!(
        resume_existing.is_none(),
        "force_new skips the scan, so a resumable thread still spawns fresh",
    );
}
