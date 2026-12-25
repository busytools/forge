//! A prompt's dispatch wiring, at the layer that answers for it: the
//! command carries the id its row is drawn from and the source a reader's
//! follow arms on, and no frame is forged here - the session task draws
//! the row when the CLI starts the prompt.
use super::*;

fn a_prompt(key: &SessionSlot) -> Command {
    Command::Prompt { key: key.clone(), text: "hello".to_owned(), attachments: Vec::new() }
}

/// A fleet with one seat, and this seat's stream off the core's fan-out.
///
/// The prompt is ACCEPTED through the dispatch intercept, which is this
/// crate's own way of saying "the core took it" without standing up a real
/// subprocess - the stub alone leaves the seat with no command sender, so
/// every dispatch is refused for a reason the fixture invented.
fn a_fleet() -> (Arc<Workspace>, mpsc::UnboundedReceiver<SeatUpdate>, SessionSlot) {
    let (ws, rx) = Workspace::testing_stub();
    ws.seed_test_project("proj", "/tmp/prompt-frame-origin");
    let seat = SessionSlot::orchestrator("TestOrg", "proj");
    ws.enable_test_dispatch_intercept();
    (ws, rx, seat)
}

/// **The routed command carries the id its row is drawn from.** The
/// session task announces this id and the CLI's lifecycle frames name it,
/// so one id here is one id on the queue's row and the CLI's own copy of
/// the message - a second id minted on the way would hold a row nothing
/// can settle.
#[test]
fn a_routed_prompt_carries_the_id_its_lifecycle_frames_name() {
    let (ws, _rx, seat) = a_fleet();

    let dispatched = ws.dispatch_from_view(a_prompt(&seat));
    assert!(dispatched.is_ok(), "precondition: the core took the prompt: {dispatched:?}");

    let wired = ws.drain_test_dispatch_buffer();
    let [Command::PromptUnder { uuid, source, .. }] = wired.as_slice() else {
        panic!("a typed dispatch wires the prompt under a minted id: {wired:?}");
    };
    assert!(!uuid.is_empty(), "and a real one, not a blank");
    assert_eq!(*source, PromptSource::You, "and as a person's send");
}

/// `/new` from any composer is forge's own command, never the CLI's. The
/// CLI answers that name as its own `/clear`, which rotates a
/// conversation forge never records - no id minted, no `SessionReplaced` -
/// so the seat is restarted here instead, and the words never reach it.
#[test]
fn a_new_prompt_restarts_the_seat_rather_than_reaching_the_cli() {
    let (ws, _rx, seat) = a_fleet();

    let dispatched = ws.dispatch_from_view(Command::Prompt {
        key: seat.clone(),
        text: "/new".to_owned(),
        attachments: Vec::new(),
    });

    assert!(dispatched.is_ok(), "the core takes a /new prompt: {dispatched:?}");
    let commands = ws.drain_test_dispatch_buffer();
    assert!(
        commands.iter().any(|c| matches!(c, Command::NewSession { key, .. } if key == &seat)),
        "the seat is restarted: {commands:?}",
    );
    assert!(
        !commands.iter().any(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. })),
        "and the words are never forwarded to the CLI: {commands:?}",
    );
}

/// `/resume <id>` is forge's too, and for a harder reason than `/new`:
/// the CLI classifies its own `/resume` as local-jsx, so it cannot run
/// away from a terminal at all. The seat is re-spawned onto the named
/// session, from the same settings a `/new` would carry.
#[test]
fn a_resume_prompt_resumes_the_seat_rather_than_reaching_the_cli() {
    let (ws, _rx, seat) = a_fleet();

    let dispatched = ws.dispatch_from_view(Command::Prompt {
        key: seat.clone(),
        text: "/resume 7f3a92e0".to_owned(),
        attachments: Vec::new(),
    });

    assert!(dispatched.is_ok(), "the core takes a /resume prompt: {dispatched:?}");
    let commands = ws.drain_test_dispatch_buffer();
    assert!(
        commands.iter().any(|c| matches!(
            c,
            Command::ResumeSession { key, session_id, .. }
                if key == &seat && session_id == "7f3a92e0"
        )),
        "the named session is resumed: {commands:?}",
    );
    assert!(
        !commands.iter().any(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. })),
        "and the words are never forwarded to the CLI: {commands:?}",
    );
}

/// `/mode <id>` and `/model <id>` dispatch their own commands on either
/// entry, so a view neither of them can run still changes both.
#[test]
fn mode_and_model_prompts_dispatch_their_own_commands() {
    let (ws, _rx, seat) = a_fleet();

    for (text, expected) in [
        (
            "/mode plan",
            Box::new(|command: &Command| {
                matches!(
                    command,
                    Command::SetMode { mode, .. }
                        if *mode == forge_primitives::permission::PermissionMode::Plan
                )
            }) as Box<dyn Fn(&Command) -> bool>,
        ),
        (
            "/model sonnet",
            Box::new(
                |command: &Command| matches!(command, Command::SetModel { model, .. } if model == "sonnet"),
            ),
        ),
    ] {
        let dispatched = ws.dispatch_from_view(Command::Prompt {
            key: seat.clone(),
            text: text.to_owned(),
            attachments: Vec::new(),
        });
        assert!(dispatched.is_ok(), "{text}: {dispatched:?}");
        let commands = ws.drain_test_dispatch_buffer();
        assert!(
            matches!(commands.as_slice(), [command] if expected(command)),
            "{text} dispatches its own command: {commands:?}",
        );
    }
}

/// A mode the CLI has no name for is answered rather than sent: the
/// command carries the enum, so an unparsed one cannot be dispatched.
///
/// A forge command answers without drawing its prompt: the prompt never
/// reaches a model, so no turn of the transcript holds it and no row is
/// drawn for it (#2816). The answer is the whole of what the reader sees.
#[test]
fn a_mode_the_cli_does_not_have_is_answered() {
    let (ws, mut rx, seat) = a_fleet();

    let dispatched = ws.dispatch_from_view(Command::Prompt {
        key: seat.clone(),
        text: "/mode sideways".to_owned(),
        attachments: vec![forge_primitives::ImageAttachment {
            data: "iVBORw0KGgo=".to_owned(),
            mime_type: "image/png".to_owned(),
        }],
    });

    assert!(dispatched.is_ok(), "{dispatched:?}");
    let updates: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert!(
        !updates.iter().any(|frame| matches!(&*frame.update, SessionUpdate::ChatAppended { .. })),
        "a prompt no model received draws no row: {updates:?}",
    );
    // The echo of the reader's own words is one of these; the answer is
    // what this case is about (its ORDER is the case above, which does not
    // need the words' text).
    let notices: Vec<(NoticeSeverity, String)> = updates
        .into_iter()
        .filter_map(|frame| match std::sync::Arc::unwrap_or_clone(frame.update) {
            SessionUpdate::Notice { severity, text, .. } => Some((severity, text)),
            _ => None,
        })
        .collect();
    assert!(
        matches!(
            notices.as_slice(),
            [(NoticeSeverity::Error, text)] if text == "Unknown mode: sideways"
        ),
        "the reader is told the mode is not one the CLI has: {notices:?}",
    );
    assert!(ws.drain_test_dispatch_buffer().is_empty(), "and nothing is dispatched");
}

/// `/effort <level>` writes the document the next launch reads, rather
/// than dispatching: the CLI carries no control request for effort.
#[test]
fn effort_writes_the_launch_document_and_answers() {
    let (ws, mut rx, seat) = a_fleet();
    // The pool's stub handle is bound to a scratch config dir, so this
    // write is a real one against a path no user reads.
    ws.seed_test_bound_session(&seat, "acct-a");
    let config_dir = ws.config_dir_for(&seat).expect("the pooled stub names a config dir");
    let path = config_dir.join("settings.json");
    let before = std::fs::read_to_string(&path).ok();

    let dispatched = ws.dispatch_from_view(Command::Prompt {
        key: seat.clone(),
        text: "/effort high".to_owned(),
        attachments: Vec::new(),
    });

    assert!(dispatched.is_ok(), "{dispatched:?}");
    let written: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&path).expect("the effort level lands in the document"),
    )
    .expect("the document parses");
    assert_eq!(written["effortLevel"], serde_json::json!("high"));
    let notices: Vec<(NoticeSeverity, String)> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|frame| match std::sync::Arc::unwrap_or_clone(frame.update) {
            SessionUpdate::Notice { severity, text, .. } => Some((severity, text)),
            _ => None,
        })
        .collect();
    assert!(
        matches!(
            notices.as_slice(),
            [(NoticeSeverity::Info, text)] if text.contains("Effort: High")
        ),
        "and the reader is told it took: {notices:?}",
    );
    assert!(ws.drain_test_dispatch_buffer().is_empty(), "nothing is dispatched");

    match before {
        Some(contents) => {
            std::fs::write(&path, contents).expect("restore the stub's document");
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// A forge name invoked wrongly is answered with the command's own usage
/// line, and dispatched nowhere: a mistyped command that reached the model
/// would read as a question.
#[test]
fn a_wrong_forge_invocation_is_answered_rather_than_dispatched() {
    let (ws, mut rx, seat) = a_fleet();

    let dispatched = ws.dispatch_from_view(Command::Prompt {
        key: seat.clone(),
        text: "/resume".to_owned(),
        // An attachment beside a wrongly invoked command never reaches a
        // model, so the echo draws the words alone.
        attachments: vec![forge_primitives::ImageAttachment {
            data: "iVBORw0KGgo=".to_owned(),
            mime_type: "image/png".to_owned(),
        }],
    });

    assert!(dispatched.is_ok(), "the core takes it: {dispatched:?}");
    let updates: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert!(
        !updates.iter().any(|frame| matches!(&*frame.update, SessionUpdate::ChatAppended { .. })),
        "a prompt no model received draws no row: {updates:?}",
    );
    let notices: Vec<(SessionSlot, NoticeSeverity, String)> = updates
        .into_iter()
        .filter_map(|frame| match std::sync::Arc::unwrap_or_clone(frame.update) {
            SessionUpdate::Notice { key, severity, text, .. } => Some((key, severity, text)),
            _ => None,
        })
        .collect();
    assert!(
        matches!(
            notices.as_slice(),
            [(key, NoticeSeverity::Error, text)]
                if key == &seat && text == "Usage: /resume <session_id>"
        ),
        "the reader is told what the command wanted: {notices:?}",
    );
    let commands = ws.drain_test_dispatch_buffer();
    assert!(commands.is_empty(), "and nothing is dispatched: {commands:?}");
}

/// One bare invocation, answered: what a view dispatches and the notices
/// that answer it.
fn bare(
    ws: &std::sync::Arc<Workspace>,
    rx: &mut mpsc::UnboundedReceiver<SeatUpdate>,
    seat: &SessionSlot,
    text: &str,
) -> Vec<(NoticeSeverity, String)> {
    let dispatched = ws.dispatch_from_view(Command::Prompt {
        key: seat.clone(),
        text: text.to_owned(),
        attachments: Vec::new(),
    });
    assert!(dispatched.is_ok(), "the core takes {text}: {dispatched:?}");
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|frame| match std::sync::Arc::unwrap_or_clone(frame.update) {
            SessionUpdate::Notice { severity, text, .. } => Some((severity, text)),
            _ => None,
        })
        .collect()
}

/// **A bare `/mode` and `/effort` answer the value in force.** The core
/// holds what the session reported, so the reader is told it rather than
/// handed the usage line (#1626).
#[test]
fn a_bare_mode_and_effort_answer_the_value_in_force() {
    let (ws, mut rx, seat) = a_fleet();
    let domain = ws.register_domain_session(seat.clone(), None);
    {
        let mut domain = domain.lock();
        domain.observed_permission_mode = Some(forge_primitives::permission::PermissionMode::Plan);
        domain.observed_effort = Some(forge_primitives::EffortLevel::High);
    }

    assert_eq!(
        bare(&ws, &mut rx, &seat, "/mode"),
        vec![(NoticeSeverity::Info, "Mode: plan".to_owned())],
        "the hook's observation is what the session runs",
    );
    assert_eq!(
        bare(&ws, &mut rx, &seat, "/effort"),
        vec![(NoticeSeverity::Info, "Effort: high".to_owned())],
    );

    // **The launch's own setting answers where no hook has reported**,
    // which is the precedence the inspector draws - the two surfaces
    // cannot disagree about the same session.
    {
        let mut domain = domain.lock();
        domain.observed_permission_mode = None;
        domain.configured_permission_mode = Some(forge_primitives::permission::PermissionMode::Ask);
        domain.observed_effort = None;
        domain.configured_effort = forge_primitives::EffortLevel::Low;
    }
    assert_eq!(
        bare(&ws, &mut rx, &seat, "/mode"),
        vec![(NoticeSeverity::Info, "Mode: default".to_owned())],
        "with nothing observed the launch's mode answers",
    );
    assert_eq!(
        bare(&ws, &mut rx, &seat, "/effort"),
        vec![(NoticeSeverity::Info, "Effort: low".to_owned())],
    );
    let commands = ws.drain_test_dispatch_buffer();
    assert!(commands.is_empty(), "and neither read dispatches anything: {commands:?}");
}

/// **A seat with no session at all answers the usage line it answered
/// before** (#1626): the read is the domain's, and a slot no task holds
/// has nothing to report.
#[test]
fn a_bare_mode_and_effort_with_no_session_answer_their_usage() {
    let (ws, mut rx, seat) = a_fleet();

    assert_eq!(
        bare(&ws, &mut rx, &seat, "/mode"),
        vec![(NoticeSeverity::Error, "Usage: /mode <id>".to_owned())],
    );
    assert_eq!(
        bare(&ws, &mut rx, &seat, "/effort"),
        vec![(NoticeSeverity::Error, "Usage: /effort <level>".to_owned())],
    );
    let commands = ws.drain_test_dispatch_buffer();
    assert!(commands.is_empty(), "and neither read dispatches anything: {commands:?}");
}

/// The guard's clauses, one row each: prose with no slash is the model's,
/// a name the CLI resolves is the CLI's, an advertised name is the CLI's,
/// and only a name nothing has is refused. Slash text this session cannot
/// run is answered where it is typed, rather than handed to the model as
/// a question, and an advertised name is forwarded to the CLI as typed.
///
/// **A slash-led first word is refused whether or not words follow it.**
/// The two readings cannot be told
/// apart at the first token, and the permissive one reopens the hole the
/// guard exists for: `/spinner now`, a typo with an argument, would reach
/// the model as a question.
#[test]
fn the_guard_refuses_only_a_name_nothing_has() {
    let (ws, mut rx, seat) = a_fleet();
    ws.seed_test_advertised_catalogues(
        &seat,
        vec![forge_primitives::AvailableCommand::new("compact", "Compact")],
        Vec::new(),
    );

    for (text, refusal, attached) in [
        ("hello", None, false),
        ("/tmp is full, why?", Some("/tmp is not yet supported"), false),
        ("/help", None, false),
        ("/compact", None, false),
        ("/compact 3", None, false),
        ("/compact3", Some("/compact3 is not yet supported"), false),
        ("/spinner now", Some("/spinner is not yet supported"), true),
    ] {
        // The rows share one fleet, so each starts from an empty stream:
        // the frame the row above drew would otherwise answer for this one.
        while rx.try_recv().is_ok() {}
        let attachments = if attached {
            vec![forge_primitives::ImageAttachment {
                data: "iVBORw0KGgo=".to_owned(),
                mime_type: "image/png".to_owned(),
            }]
        } else {
            Vec::new()
        };
        let dispatched = ws.dispatch_from_view(Command::Prompt {
            key: seat.clone(),
            text: text.to_owned(),
            attachments,
        });
        assert!(dispatched.is_ok(), "{text}: {dispatched:?}");
        if let Some(expected) = refusal {
            let updates: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
            assert!(
                !updates
                    .iter()
                    .any(|frame| matches!(&*frame.update, SessionUpdate::ChatAppended { .. })),
                "{text}: a prompt no model received draws no row: {updates:?}",
            );
            // The echo of the words is on the stream too, after the fix
            // that put the answer under them; the refusal is what this row
            // is about.
            let notices: Vec<(NoticeSeverity, String)> = updates
                .into_iter()
                .filter_map(|frame| match std::sync::Arc::unwrap_or_clone(frame.update) {
                    SessionUpdate::Notice { severity, text, .. } => Some((severity, text)),
                    _ => None,
                })
                .collect();
            assert!(
                matches!(
                    notices.as_slice(),
                    [(NoticeSeverity::Error, text)] if text == expected
                ),
                "{text} is refused with {expected:?}, got {notices:?}",
            );
            assert!(ws.drain_test_dispatch_buffer().is_empty(), "{text} reaches nothing");
        } else {
            let commands = ws.drain_test_dispatch_buffer();
            assert!(
                matches!(
                    commands.as_slice(),
                    [Command::Prompt { text: forwarded, .. }
                        | Command::PromptUnder { text: forwarded, .. }]
                        if forwarded.as_str() == text
                ),
                "{text} is the CLI's: {commands:?}",
            );
        }
    }
}

/// Effort is user-level, so it lands even when the seat has no session
/// behind it: what it writes is the document a launch reads, not anything
/// about a run.
#[test]
fn effort_lands_for_a_seat_with_no_live_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.seed_test_project("proj", "/tmp/prompt-frame-origin");
    ws.enable_test_dispatch_intercept();

    ws.dispatch_from_view(Command::Prompt {
        key: SessionSlot::orchestrator("TestOrg", "proj"),
        text: "/effort low".to_owned(),
        attachments: Vec::new(),
    })
    .expect("the core takes it");

    let written =
        std::fs::read_to_string(dir.path().join("settings.json")).expect("the document is written");
    let document: serde_json::Value = serde_json::from_str(&written).expect("it parses");
    assert_eq!(document["effortLevel"], serde_json::json!("low"));
    let notices: Vec<(NoticeSeverity, String)> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|frame| match std::sync::Arc::unwrap_or_clone(frame.update) {
            SessionUpdate::Notice { severity, text, .. } => Some((severity, text)),
            _ => None,
        })
        .collect();
    assert!(
        matches!(notices.as_slice(), [(NoticeSeverity::Info, _)]),
        "and the reader is told it took: {notices:?}",
    );
}

/// A spawn a view could not complete is completed by the core: a client
/// has no config to read, so what it sends carries none, and the settings
/// the launch reads are built from the settings documents instead.
#[test]
fn a_spawn_without_settings_gets_them_from_the_documents() {
    // A config dir of its own, so the line the spawn carries is read from
    // a document this test wrote rather than from the machine's.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("settings.json"), br#"{ "effortLevel": "low" }"#)
        .expect("seed the document");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.enable_test_dispatch_intercept();

    ws.dispatch_from_view(Command::SpawnProject {
        project_name: "proj".to_owned(),
        launch_settings: SessionLaunchSettings::default(),
    })
    .expect("the core takes it");

    let commands = ws.drain_test_dispatch_buffer();
    let [Command::SpawnProject { launch_settings, .. }] = commands.as_slice() else {
        panic!("the spawn was not the command routed: {commands:?}");
    };
    let settings = launch_settings.settings.as_ref().expect("the documents filled it in");
    assert_eq!(
        settings["effortLevel"],
        serde_json::json!("low"),
        "the value the document holds, which a bare spawn would not have carried",
    );
}

/// The mirror: a spawn that built its own settings keeps them, so the
/// caller's snapshot is not silently replaced by the core's read.
#[test]
fn a_spawn_that_supplied_settings_keeps_them() {
    let (ws, _rx, _seat) = a_fleet();
    let supplied = SessionLaunchSettings {
        settings: Some(serde_json::json!({ "model": "haiku" })),
        ..SessionLaunchSettings::default()
    };

    ws.dispatch_from_view(Command::SpawnProject {
        project_name: "proj".to_owned(),
        launch_settings: supplied,
    })
    .expect("the core takes it");

    let commands = ws.drain_test_dispatch_buffer();
    let [Command::SpawnProject { launch_settings, .. }] = commands.as_slice() else {
        panic!("the spawn was not the command routed: {commands:?}");
    };
    assert_eq!(
        launch_settings.settings,
        Some(serde_json::json!({ "model": "haiku" })),
        "the caller's own settings are left alone",
    );
}

/// A session that has advertised nothing refuses nothing: an empty
/// catalogue is not knowing what the CLI offers, and refusing on
/// ignorance would drop names it does have.
#[test]
fn a_session_that_advertised_nothing_refuses_nothing() {
    let (ws, _rx, seat) = a_fleet();

    let dispatched = ws.dispatch_from_view(Command::Prompt {
        key: seat.clone(),
        text: "/compact".to_owned(),
        attachments: Vec::new(),
    });

    assert!(dispatched.is_ok(), "the core takes it: {dispatched:?}");
    let commands = ws.drain_test_dispatch_buffer();
    assert!(
        matches!(commands.as_slice(), [Command::Prompt { .. } | Command::PromptUnder { .. }]),
        "nothing is refused before the CLI has said what it has: {commands:?}",
    );
}

/// A name that only LOOKS like a forge command is the reader's prose, and
/// reaches the model as they typed it.
#[test]
fn a_prompt_that_only_starts_like_a_forge_command_is_still_a_prompt() {
    let (ws, _rx, seat) = a_fleet();

    let dispatched = ws.dispatch_from_view(Command::Prompt {
        key: seat.clone(),
        text: "/newer please".to_owned(),
        attachments: Vec::new(),
    });

    assert!(dispatched.is_ok(), "the core takes it: {dispatched:?}");
    let commands = ws.drain_test_dispatch_buffer();
    assert!(
        matches!(
            commands.as_slice(),
            [Command::Prompt { text, .. } | Command::PromptUnder { text, .. }]
                if text == "/newer please"
        ),
        "a near miss is prose: {commands:?}",
    );
}

/// **A routed prompt draws no row at dispatch.** The queue carries its
/// words and the row lands when the CLI starts it (#2816); a frame forged
/// here would sit above the answer the running turn was still writing.
#[test]
fn a_routed_prompt_draws_no_row_from_the_dispatcher() {
    let (ws, mut rx, seat) = a_fleet();

    ws.dispatch_from_view(a_prompt(&seat)).expect("the core took the prompt");

    let mut drawn = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        if let SessionUpdate::ChatAppended { msg, .. } = &*frame.update {
            drawn.push(msg.clone());
        }
    }
    assert!(
        drawn.is_empty(),
        "the queue carries the words and the CLI's start draws the row, so dispatch forges \
             none: {drawn:?}",
    );
    assert!(!ws.drain_test_dispatch_buffer().is_empty(), "the prompt itself is wired");
}

/// **A workspace prompt forges no frame at dispatch.** Its row draws at
/// the CLI's `started` from the queue's words; a frame here would draw the
/// same words above the answer the running turn is still writing.
#[test]
fn a_workspace_prompt_emits_no_frame_at_dispatch() {
    let (ws, mut rx, seat) = a_fleet();

    let _ = ws.dispatch_workspace_prompt(&seat, "run the morning summary".to_owned());

    assert!(
        rx.try_recv().is_err(),
        "nothing is forged at dispatch: the row draws where the CLI starts it",
    );
}

/// A prompt the core refuses draws nothing anywhere.
///
/// It never reached a model, so there is no turn to draw - and a frame for
/// one would open a live turn in every view but the sender, while the
/// refusal is written to the asking socket alone. Those views cannot learn
/// why, so the turn bar spins for the life of the connection.
#[test]
fn a_refused_prompt_emits_no_frame() {
    // No intercept: the dispatch takes the real path and is refused, which
    // is the case this pins.
    let (ws, mut rx) = Workspace::testing_stub();
    let nowhere = SessionSlot::orchestrator("TestOrg", "no-such-project");

    let refused = ws.dispatch(a_prompt(&nowhere));

    assert!(refused.is_err(), "precondition: the core holds no session here: {refused:?}");
    assert!(rx.try_recv().is_err(), "a refused prompt opened a turn in every view but the sender");
}

/// **The config's profile names reach the fleet's resolver.** The boot
/// copies this pair straight into `configure_profiles`; an org's fallback
/// arrives keyed by its name, and a project's override by its
/// `(org, project)`.
#[test]
fn the_configs_profile_names_reach_the_fleet_as_org_and_project_maps() {
    let dir = tempfile::tempdir().expect("tempdir");
    let forge = crate::config::ensure_forge_data_dir(dir.path()).expect("forge/ dir");
    std::fs::write(
        forge.join("forge.toml"),
        r#"
[[accounts]]
display_name = "main"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[orgs]]
name = "Busytools"
accounts = ["main"]
browser_profile = "work"

  [[orgs.projects]]
  name = "forge"
  path = "/tmp/forge"

  [[orgs.projects]]
  name = "apply"
  path = "/tmp/apply"
  browser_profile = "job"

[[orgs]]
name = "Personal"
accounts = ["main"]

  [[orgs.projects]]
  name = "notes"
  path = "/tmp/notes"
"#,
    )
    .expect("the config is written");
    let config = load_from_dir(dir.path()).expect("the config loads");
    let (ws, _rx) =
        Workspace::testing_stub_with_config(dir.path().to_owned(), config).expect("the stub");
    let (orgs, projects) = ws.browser_profile_config();
    assert_eq!(orgs.get("Busytools").map(String::as_str), Some("work"), "the org's key");
    assert_eq!(orgs.get("Personal").map(String::as_str), Some("default"), "no key is default");
    assert_eq!(
        projects.get(&("Busytools".to_owned(), "apply".to_owned())).map(String::as_str),
        Some("job"),
        "the project's override, keyed by its org and name",
    );
    assert_eq!(
        projects.get(&("Busytools".to_owned(), "forge".to_owned())).map(String::as_str),
        Some("work"),
        "a project with no key carries the org's",
    );
}
