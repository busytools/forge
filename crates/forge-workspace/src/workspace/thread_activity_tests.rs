use super::*;
use crate::protocol::PendingInteractionSlot;
use crate::threads::ThreadEntry;
use forge_primitives::{SessionLifecycleState as L, ThreadLiveness};
use std::time::SystemTime;

fn entry(key: &str, status: ThreadLiveness) -> ThreadEntry {
    ThreadEntry {
        label: "implementer".into(),
        charter: "test charter".into(),
        slot: SessionSlot::from_str_for_test(key),
        session_id: None,
        spawn_nonce: crate::threads::test_spawn_nonce(),
        status,
        spawned_at: SystemTime::UNIX_EPOCH,
        spawned_by: SessionSlot::from_str_for_test("orchestrator-uuid"),
        needs_tag: false,
        is_git_repo_at_spawn: false,
        cwd: None,
        diagnostic: None,
        kick: None,
    }
}

/// The same derivation has to be reachable by slot: a project orchestrator has
/// no `ThreadEntry` to hand `thread_activity`, and a view drawing the
/// orchestrator's row needs its state from somewhere.
#[test]
fn session_activity_reads_a_slot_with_no_thread_entry() {
    let (ws, _rx) = Workspace::testing_stub();

    assert_eq!(
        ws.session_activity(&SessionSlot::from_str_for_test("s-gone")),
        L::Sleeping,
        "a slot with no domain session is asleep, not idle",
    );

    let blocked = SessionSlot::from_str_for_test("s-blocked");
    let domain = ws.register_domain_session(blocked.clone(), None);
    {
        let mut guard = domain.lock();
        guard.turn_pending = true;
        let (tx, _rx) = tokio::sync::oneshot::channel();
        guard.pending_interactions.insert("tool-1".to_owned(), testing::test_permission(tx));
    }
    assert_eq!(
        ws.session_activity(&blocked),
        L::Attention,
        "a turn in flight holding a pending interaction needs a person",
    );
}

/// Two states the lifecycle derivation has to reach or a view cannot
/// draw them: a session held on `/login`, and one whose last attempt
/// to start failed and has not been retried. Both are facts about the
/// session, so the core answers them rather than each view folding
/// them out of the events it happened to see.
#[test]
fn session_activity_reaches_login_and_failure() {
    let (ws, _rx) = Workspace::testing_stub();
    let held = SessionSlot::from_str_for_test("s-login");
    let domain = ws.register_domain_session(held.clone(), None);
    assert_eq!(ws.session_activity(&held), L::Idle, "a fresh domain is idle");

    {
        let mut guard = domain.lock();
        guard.awaiting_login = true;
        // A login wait is not a turn, so a state that claims one is in
        // flight must not outrank it.
        guard.turn_pending = true;
    }
    assert_eq!(
        ws.session_activity(&held),
        L::AuthRequired,
        "a session waiting on /login cannot proceed, whatever its turn state says",
    );

    // The signal that actually arrives: a turn that died on a missing
    // credential. Without it the state is unreachable and the row draws
    // a calm idle for a session held on `/login`.
    let by_error = SessionSlot::from_str_for_test("s-login-error");
    let domain = ws.register_domain_session(by_error.clone(), None);
    let auth_message = "authentication failed: please log in";
    crate::session_task::apply_event_to_domain(
        &mut domain.lock(),
        &forge_agent::client::AgentEvent::TurnError {
            session_id: "uuid".to_owned(),
            message: auth_message.to_owned(),
            class: forge_agent::translate::error_handling::classify_turn_error(auth_message),
        },
    );
    assert_eq!(
        ws.session_activity(&by_error),
        L::AuthRequired,
        "a turn error the classifier calls auth-required holds the session on /login",
    );

    // A failed attempt is recorded where the failure releases the
    // session, so it survives the release.
    let dead = SessionSlot::from_str_for_test("s-dead");
    ws.record_spawn_failure(&dead, "OAuth token expired");
    assert_eq!(ws.session_activity(&dead), L::Failed, "an unrecovered failure is failed");
    assert_eq!(ws.spawn_failure(&dead).as_deref(), Some("OAuth token expired"), "and carries why");

    // Registering a domain is not what clears it. Production hoists a
    // domain itself rather than registering one, so the clear lives in
    // the `Connected` arm - see `a_connection_failure_is_recorded_and_
    // a_connected_clears_it`, which drives a real task through both.
    ws.register_domain_session(dead.clone(), None);
    assert_eq!(
        ws.spawn_failure(&dead).as_deref(),
        Some("OAuth token expired"),
        "registering a domain does not clear the record, because production never registers one",
    );
    assert_eq!(
        ws.session_activity(&dead),
        L::Failed,
        "so the slot still reads failed until something connects",
    );
}

/// The row's summary is the same two answers the separate reads give,
/// from one ledger walk: the strongest ask and the count behind it.
#[test]
fn the_summary_matches_the_two_separate_reads() {
    let (ws, _rx) = Workspace::testing_stub();
    let seat = SessionSlot::orchestrator("TestOrg", "forge");
    ws.seed_test_pending_interaction(&seat, PendingInteractionKind::SlackDraft);
    ws.seed_test_pending_interaction(&seat, PendingInteractionKind::Question);

    assert_eq!(
        ws.pending_interaction_summary(&seat),
        (ws.pending_interaction(&seat), ws.pending_interaction_depth(&seat)),
        "one walk answers what the two reads answer",
    );
    assert_eq!(
        ws.pending_interaction_summary(&seat),
        (Some(PendingInteractionKind::Question), 2),
        "the question outranks the draft, and both are counted",
    );
}

/// What a session is waiting on a person for, which is what a
/// needs-you row has to name. A question outranks a permission prompt,
/// so a slot holding both reads as the question.
#[test]
fn pending_interaction_answers_the_kind_a_slot_is_waiting_on() {
    let (ws, _rx) = Workspace::testing_stub();
    let held = |name: &str, slots: Vec<PendingInteractionSlot>| {
        let key = SessionSlot::from_str_for_test(name);
        let domain = ws.register_domain_session(key.clone(), None);
        {
            let mut guard = domain.lock();
            for (index, slot) in slots.into_iter().enumerate() {
                guard.pending_interactions.insert(format!("{name}-{index}"), slot);
            }
        }
        key
    };
    let permission = || {
        let (tx, _rx) = tokio::sync::oneshot::channel();
        testing::test_permission(tx)
    };
    let question = || {
        let (tx, _rx) = tokio::sync::oneshot::channel();
        testing::test_question(tx)
    };

    assert_eq!(
        ws.pending_interaction(&SessionSlot::from_str_for_test("p-none")),
        None,
        "a slot with no domain session is waiting on nothing",
    );

    let asked = held("p-question", vec![question()]);
    assert_eq!(
        ws.pending_interaction(&asked),
        Some(PendingInteractionKind::Question),
        "a held question is what the slot is waiting on",
    );

    let prompted = held("p-permission", vec![permission()]);
    assert_eq!(
        ws.pending_interaction(&prompted),
        Some(PendingInteractionKind::Permission),
        "a permission prompt alone is what the slot is waiting on",
    );

    let both = held("p-both", vec![permission(), question()]);
    assert_eq!(
        ws.pending_interaction(&both),
        Some(PendingInteractionKind::Question),
        "a question outranks the permission prompt beside it",
    );
}

/// The compiler's half of the census: the exhaustive match naming an
/// ask's needs-you kind, and the kind list it implies.
///
/// **A new `PendingAsk` variant cannot be named without being mapped.**
/// The generated match is exhaustive, so the variant must be added to
/// this one list, and `ASK_KINDS` grows with it. The guard test then
/// compares that list against the sources the workspace actually
/// registered - so a variant whose source was never registered fails
/// the test rather than being quietly uncounted.
macro_rules! ask_census {
    ($($kind:ident => $variant:ident),* $(,)?) => {
        ask_census!(@match; [] $($kind $variant,)*);

        /// Every ask kind the list names, one entry per `PendingAsk`
        /// variant.
        const ASK_KINDS: &[PendingInteractionKind] = &[ $( PendingInteractionKind::$kind, )* ];
    };
    (@match; [$($arms:tt)*]) => {
        /// The kind a needs-you row draws for an ask - exhaustive, and
        /// generated from the same list as `ASK_KINDS`.
        fn needs_you_kind(ask: &crate::protocol::PendingAsk) -> PendingInteractionKind {
            match ask {
                $($arms)*
            }
        }
    };
    (@match; [$($arms:tt)*] $kind:ident $variant:ident, $($rest:tt)*) => {
        ask_census!(@match;
            [$($arms)* crate::protocol::PendingAsk::$variant(_) => PendingInteractionKind::$kind,]
            $($rest)*);
    };
}

ask_census! {
    Question => Question,
    Permission => Permission,
    SlackDraft => SlackDraft,
    BrowserHandOff => BrowserHandOff,
    TerminalHandOff => TerminalHandOff,
    DocumentHandOff => DocumentHandOff,
    SettingsWrite => SettingsWrite,
    Vault => Vault,
    Vault => VaultBatch,
}

/// Park one ask of `kind` on a seat of its own and answer the seat.
///
/// A prompt is inserted into the session's pending set the way
/// `session_task` parks one, taking the ask's number; every registry kind
/// goes through its own registration. Both are the app's path.
///
/// The terminal takes the seeded project's orchestrator slot because its PTY
/// resolves a cwd; every other kind gets a fresh seat, so nothing parked
/// here competes with another kind for the same row.
async fn park_one(
    ws: &std::sync::Arc<Workspace>,
    name: &str,
    kind: PendingInteractionKind,
) -> (SessionSlot, Option<uuid::Uuid>) {
    let seat = if kind == PendingInteractionKind::TerminalHandOff {
        SessionSlot::orchestrator("TestOrg", "guard")
    } else {
        SessionSlot::from_str_for_test(name)
    };
    let domain = ws.register_domain_session(seat.clone(), None);
    domain.lock().turn_pending = true;
    let id = match kind {
        PendingInteractionKind::Question => {
            let (tx, _rx) = tokio::sync::oneshot::channel();
            ws.domain_session_for(&seat)
                .expect("the seat's own domain")
                .lock()
                .pending_interactions
                .insert(format!("{name}-0"), testing::test_question(tx));
            // The arrival is what numbers a prompt; the direct insert
            // stands in for it.
            ws.note_ask(&seat);
            None
        }
        PendingInteractionKind::Permission => {
            let (tx, _rx) = tokio::sync::oneshot::channel();
            ws.domain_session_for(&seat)
                .expect("the seat's own domain")
                .lock()
                .pending_interactions
                .insert(format!("{name}-0"), testing::test_permission(tx));
            ws.note_ask(&seat);
            None
        }
        PendingInteractionKind::SlackDraft => {
            let (id, _decision) = ws.slack.register_slack_draft(
                &seat,
                forge_primitives::slack::SlackDraft {
                    id: uuid::Uuid::new_v4(),
                    workspace: "acme".to_owned(),
                    conversation: "C1".to_owned(),
                    conversation_label: "acme".to_owned(),
                    thread_ts: None,
                    text: "hello".to_owned(),
                    operation: forge_primitives::slack::SlackDraftOperation::Post,
                    thread: None,
                    tagged: Vec::new(),
                },
            );
            Some(id)
        }
        PendingInteractionKind::BrowserHandOff => {
            let (id, _answer) = ws
                .register_browser_hand_off(&seat, "solve the CAPTCHA", "T2")
                .await
                .expect("the browser hand-off parks");
            Some(id)
        }
        PendingInteractionKind::TerminalHandOff => {
            let entry = ws.terminal_for(&seat).expect("a terminal");
            let (id, _answer) = ws
                .register_terminal_hand_off(&seat, entry.id, "the sudo password")
                .expect("the terminal hand-off parks");
            Some(id)
        }
        PendingInteractionKind::DocumentHandOff => {
            let (id, _ending) = ws.register_document_hand_off(
                &seat,
                "/proj/docs/plan.md",
                true,
                "approve the plan before I cut it",
            );
            Some(id)
        }
        PendingInteractionKind::SettingsWrite => {
            let (id, _answer) = ws.register_settings_write(
                &seat,
                forge_primitives::settings::SettingsWriteAsk {
                    id: uuid::Uuid::new_v4(),
                    edits: vec![forge_primitives::settings::SettingsWriteChange {
                        key: "sessions.heal_attempts".to_owned(),
                        current: serde_json::json!(2),
                        proposed: serde_json::json!(4),
                        unset: false,
                        removed: false,
                    }],
                },
            );
            Some(id)
        }
        PendingInteractionKind::Vault => {
            let (id, _answer) = ws.vault_asks.register(
                &seat,
                forge_primitives::vault::VaultDraft::new(
                    forge_primitives::vault::VaultTool::Search,
                    "search for 'bank'",
                ),
                false,
            );
            Some(id)
        }
    };
    (seat, id)
}

/// The kinds the guard parks: **the registered ask sources' own lists**,
/// plus the two the session's own pending set carries. The list is what
/// the core reads, so parking one of each is parking every kind the
/// needs-you path can answer.
fn registered_kinds(ws: &Workspace) -> Vec<PendingInteractionKind> {
    let mut kinds: Vec<PendingInteractionKind> = ws
        .ask_sources
        .iter()
        .flat_map(|source| forge_primitives::AskSource::kinds(source.as_ref()).iter().copied())
        .collect();
    kinds.push(PendingInteractionKind::Question);
    kinds.push(PendingInteractionKind::Permission);
    kinds
}

/// **Every ask kind is a needs-you kind.** Each kind a registered source
/// raises (plus the two the session's own pending set carries) is parked
/// on a seat of its own and must read the kind back, say `Attention`,
/// count exactly one, carry its own number - the last what proves a
/// registration announced its ask, and for a prompt what proves its
/// arrival was numbered - and be in the pending-asks read a late view
/// makes. The terminal is here because it drew in the dock and marked
/// nothing (#2954).
///
/// **The table is the registration, not a second list.** The kinds come
/// from the sources the workspace registered, and the compiler's census
/// is checked against them in both directions - so a kind with no
/// registered source, and a source raising a kind the census does not
/// name, each fail here rather than being quietly uncounted.
#[tokio::test]
async fn every_ask_kind_marks_its_seat() {
    let (ws, _rx) = Workspace::testing_stub();
    ws.seed_test_project("guard", "/tmp");
    let (calls, _heard) = tokio::sync::mpsc::unbounded_channel();
    ws.install_browser_host(std::sync::Arc::new(crate::browser::testing::StubHost { calls }));

    let kinds = registered_kinds(&ws);
    for kind in ASK_KINDS {
        assert!(
            kinds.contains(kind),
            "{kind:?} is named by the census but no registered source raises it",
        );
    }
    for kind in &kinds {
        assert!(
            ASK_KINDS.contains(kind),
            "{kind:?} is raised by a registered source but the census does not name it",
        );
    }

    let mut named: Vec<PendingInteractionKind> = Vec::new();
    for (index, kind) in kinds.iter().enumerate() {
        assert!(
            !named.contains(kind),
            "{kind:?} is named by two ask sources, so one of them is never parked",
        );
        named.push(*kind);
        let (seat, id) = park_one(&ws, &format!("ask-{index}"), *kind).await;
        let asks = ws.pending_asks(&seat);
        assert_eq!(asks.len(), 1, "one ask parked on {}", seat.display());
        assert_eq!(
            needs_you_kind(&asks[0]),
            *kind,
            "the parked ask names the kind {} draws for it",
            seat.display(),
        );
        assert_eq!(
            ws.pending_interaction(&seat),
            Some(*kind),
            "the needs-you kind for {}",
            seat.display(),
        );
        assert_eq!(
            ws.session_activity(&seat),
            L::Attention,
            "the lifecycle for {} is what every needs mark draws",
            seat.display(),
        );
        assert_eq!(
            ws.pending_interaction_depth(&seat),
            1,
            "the depth counts exactly the ask on {}",
            seat.display(),
        );
        assert_eq!(
            ws.pending_request_seq(&seat),
            1,
            "and the ask has its own identity on {}",
            seat.display(),
        );
        if *kind == PendingInteractionKind::BrowserHandOff {
            let id = id.expect("the hand-off's id");
            assert!(
                asks.iter().any(|ask| matches!(
                    ask,
                    crate::protocol::PendingAsk::BrowserHandOff(held) if held.id == id
                )),
                "the hand-off is in the read a late view makes",
            );
            let other = SessionSlot::from_str_for_test("other-uuid");
            assert!(
                !ws.pending_asks(&other)
                    .iter()
                    .any(|ask| matches!(ask, crate::protocol::PendingAsk::BrowserHandOff(_))),
                "and another seat's read does not carry it",
            );
        }
        match (*kind, id) {
            (PendingInteractionKind::DocumentHandOff, Some(id)) => {
                assert!(ws.resolve_document_hand_off(
                    id,
                    &seat,
                    forge_primitives::document::DocumentHandOffEnding::Approve {
                        review_id: None,
                        note: None,
                    },
                ));
                assert_eq!(ws.session_activity(&seat), L::Running, "answered, the turn runs again");
                assert_eq!(ws.pending_interaction(&seat), None, "and the row stands down");
            }
            (PendingInteractionKind::Vault, Some(id)) => {
                assert!(ws.vault_asks.resolve(
                    id,
                    &seat,
                    forge_primitives::vault::VaultAskAnswer {
                        decision: forge_primitives::vault::VaultAskDecision::Decline,
                        master_password: None,
                        two_factor: None,
                        released: None,
                    },
                ));
                assert!(
                    !ws.vault_asks.settle(
                        id,
                        &seat,
                        forge_primitives::vault::VaultAskEnding::Declined,
                    ),
                    "the id is spent with the answer: the answer path emitted the ending already",
                );
                assert_eq!(ws.session_activity(&seat), L::Running, "answered, the turn runs again");
            }
            _ => {}
        }
    }

    // A seat holding nothing is the control: every assertion above reads
    // a parked ask, so a predicate that answered every seat would still
    // have to answer this one not at all. An active turn advancing on its
    // own reads `Running`, and another seat's ask is not this seat's news.
    let quiet = SessionSlot::from_str_for_test("ask-quiet");
    let domain = ws.register_domain_session(quiet.clone(), None);
    domain.lock().turn_pending = true;
    assert_eq!(ws.pending_interaction(&quiet), None);
    assert_eq!(ws.pending_interaction_depth(&quiet), 0);
    assert_eq!(ws.session_activity(&quiet), L::Running);

    ws.close_terminal(&SessionSlot::orchestrator("TestOrg", "guard"));
}

/// **The row names the strongest ask; the dock fronts its own queue.**
/// The adjacencies pinned here are hand-off over question, hand-off over
/// draft, and draft over settings write - one per run of the fixed order
/// in [`Workspace::pending_interaction`]; the ends of each run stand for
/// the rest. `pending_asks` still leads with the draft, because a card
/// is what a person reads first.
#[tokio::test]
async fn the_row_names_the_strongest_ask_and_the_dock_fronts_the_draft() {
    let (ws, _rx) = Workspace::testing_stub();
    ws.seed_test_project("guard", "/tmp");

    let seat = SessionSlot::orchestrator("TestOrg", "guard");
    let entry = ws.terminal_for(&seat).expect("a terminal");
    let (_id, _answer) = ws
        .register_terminal_hand_off(&seat, entry.id, "the sudo password")
        .expect("the terminal hand-off parks");
    ws.seed_test_pending_interaction(&seat, PendingInteractionKind::Question);
    assert_eq!(
        ws.pending_interaction(&seat),
        Some(PendingInteractionKind::TerminalHandOff),
        "the terminal hand-off outranks the question beside it",
    );

    let other = SessionSlot::from_str_for_test("precedence-other");
    ws.register_domain_session(other.clone(), None).lock().turn_pending = true;
    let (_id, _ending) = ws.register_document_hand_off(
        &other,
        "/proj/docs/plan.md",
        true,
        "approve the plan before I cut it",
    );
    ws.seed_test_pending_interaction(&other, PendingInteractionKind::SlackDraft);
    assert_eq!(
        ws.pending_interaction(&other),
        Some(PendingInteractionKind::DocumentHandOff),
        "the document hand-off outranks the Slack draft beside it",
    );
    assert!(
        matches!(ws.pending_asks(&other).first(), Some(crate::protocol::PendingAsk::SlackDraft(_))),
        "the dock still fronts the draft",
    );

    let third = SessionSlot::from_str_for_test("precedence-third");
    ws.seed_test_pending_interaction(&third, PendingInteractionKind::SettingsWrite);
    ws.seed_test_pending_interaction(&third, PendingInteractionKind::SlackDraft);
    assert_eq!(
        ws.pending_interaction(&third),
        Some(PendingInteractionKind::SlackDraft),
        "the Slack draft outranks the settings write beside it",
    );

    ws.close_terminal(&seat);
}

/// **A second ask of the same kind is a second number.** The registries
/// that park a draft, a settings write and a vault call each note the ask
/// they hold, so a second one on the same seat is news to a client rather
/// than reusing the first one's identity.
#[test]
fn every_registry_ask_gets_its_own_number() {
    let (ws, _rx) = Workspace::testing_stub();
    let seat = SessionSlot::from_str_for_test("w-registry-numbers");
    let draft = |text: &str| forge_primitives::slack::SlackDraft {
        id: uuid::Uuid::new_v4(),
        workspace: "acme".to_owned(),
        conversation: "C1".to_owned(),
        conversation_label: "acme".to_owned(),
        thread_ts: None,
        text: text.to_owned(),
        operation: forge_primitives::slack::SlackDraftOperation::Post,
        thread: None,
        tagged: Vec::new(),
    };

    let (_id, _decision) = ws.slack.register_slack_draft(&seat, draft("first"));
    assert_eq!(ws.pending_request_seq(&seat), 1, "the first draft is an ask");
    // A seat with no domain still holds a registry ask, and the kind
    // answers through the ledger's no-domain arm.
    assert_eq!(
        ws.pending_interaction(&seat),
        Some(PendingInteractionKind::SlackDraft),
        "the draft is the seat's needs-you kind with no domain at all",
    );
    let (_id, _decision) = ws.slack.register_slack_draft(&seat, draft("second"));
    assert_eq!(ws.pending_request_seq(&seat), 2, "a second draft is a second ask");

    let (_id, _answer) = ws.register_settings_write(
        &seat,
        forge_primitives::settings::SettingsWriteAsk {
            id: uuid::Uuid::new_v4(),
            edits: vec![forge_primitives::settings::SettingsWriteChange {
                key: "sessions.heal_attempts".to_owned(),
                current: serde_json::json!(2),
                proposed: serde_json::json!(4),
                unset: false,
                removed: false,
            }],
        },
    );
    assert_eq!(ws.pending_request_seq(&seat), 3, "a settings write is an ask");
    let (_id, _answer) = ws.vault_asks.register(
        &seat,
        forge_primitives::vault::VaultDraft::new(
            forge_primitives::vault::VaultTool::Search,
            "search for 'bank'",
        ),
        false,
    );
    assert_eq!(ws.pending_request_seq(&seat), 4, "a vault call is an ask");
    assert_eq!(
        ws.pending_interaction_depth(&seat),
        4,
        "and the depth sums all four rather than any one of them",
    );
}

/// **The sequence is the ask's identity, and a read never moves it.**
/// Two asks on one seat are two numbers; reading the roster is not an
/// ask, so a client can tell the first from the second without seeing
/// the depth move and be fooled by an answer that shrinks the batch.
#[test]
fn every_ask_gets_its_own_number() {
    let (ws, _rx) = Workspace::testing_stub();
    let seat = SessionSlot::from_str_for_test("w-numbered");
    assert_eq!(ws.pending_request_seq(&seat), 0, "a seat nothing asked is zero");

    ws.note_ask(&seat);
    assert_eq!(ws.pending_request_seq(&seat), 1);
    ws.note_ask(&seat);
    assert_eq!(ws.pending_request_seq(&seat), 2, "a second ask is a second number");
    assert_eq!(
        ws.pending_request_seq(&SessionSlot::from_str_for_test("w-quiet")),
        0,
        "another seat's asks are not this seat's",
    );
}

/// What a view that attached after the prompt landed reads: the requests
/// the core kept beside the answer's oneshots, which is the only place
/// they survive a stream that carries each once.
///
/// **The list in arrival order**, because a parallel batch parks several
/// at once and the read is all a mid-batch attach has - and the dock
/// draws the front, which is the oldest, so the order is the read's own
/// contract and not a reader's choice.
#[test]
fn pending_asks_reads_the_requests_the_core_kept_in_order() {
    let (ws, _rx) = Workspace::testing_stub();
    let held = |name: &str, slots: Vec<PendingInteractionSlot>| {
        let key = SessionSlot::from_str_for_test(name);
        let domain = ws.register_domain_session(key.clone(), None);
        {
            let mut guard = domain.lock();
            for (index, slot) in slots.into_iter().enumerate() {
                guard.pending_interactions.insert(format!("{name}-{index}"), slot);
            }
        }
        key
    };
    let permission = || {
        let (tx, _rx) = tokio::sync::oneshot::channel();
        testing::test_permission(tx)
    };
    let question = || {
        let (tx, _rx) = tokio::sync::oneshot::channel();
        testing::test_question(tx)
    };

    assert!(
        ws.pending_asks(&SessionSlot::from_str_for_test("a-none")).is_empty(),
        "a slot holding nothing kept nothing to read back",
    );

    let prompted = held("a-permission", vec![permission()]);
    let asks = ws.pending_asks(&prompted);
    assert_eq!(asks.len(), 1, "a held permission prompt reads back");
    assert!(
        matches!(asks[0], crate::protocol::PendingAsk::Permission(_)),
        "and reads back as the kind it is",
    );
    assert_eq!(
        asks[0].tool_id(),
        Some(testing::TEST_TOOL_ID),
        "naming the call an answer addresses"
    );

    let asked = held("a-question", vec![question()]);
    assert!(
        matches!(ws.pending_asks(&asked)[0], crate::protocol::PendingAsk::Question(_)),
        "a held question reads back as the kind it is",
    );

    // A parallel batch, in the order the requests parked: the read hands
    // both back with the permission prompt leading, because it parked
    // first - the view's own queue rule.
    let both = held("a-both", vec![permission(), question()]);
    let asks = ws.pending_asks(&both);
    assert_eq!(asks.len(), 2, "both asks of a parallel batch read back");
    assert!(
        matches!(asks[0], crate::protocol::PendingAsk::Permission(_))
            && matches!(asks[1], crate::protocol::PendingAsk::Question(_)),
        "oldest first, which is the front a dock draws",
    );

    // A repeated call id replaces in place rather than parking twice: the
    // set is keyed by the call an answer addresses.
    let repeated = SessionSlot::from_str_for_test("a-repeat");
    let domain = ws.register_domain_session(repeated.clone(), None);
    {
        let mut guard = domain.lock();
        guard.pending_interactions.insert("a-call".to_owned(), permission());
        guard.pending_interactions.insert("a-call".to_owned(), question());
    }
    let asks = ws.pending_asks(&repeated);
    assert_eq!(asks.len(), 1, "a repeated call id does not park twice");
    assert!(
        matches!(asks[0], crate::protocol::PendingAsk::Question(_)),
        "and the newer slot is the one held",
    );
}

/// The statuspage answer is the same for every viewer, and it has to
/// outlive any one of them: the probe lives in the core, so a client
/// that attaches later still sees a service status at all. The answer
/// is held as well as announced, so a view that attached after the one
/// update that carried it can still read it.
#[tokio::test]
async fn the_service_status_is_held_and_announced() {
    use forge_primitives::cloud::service_status::{ServiceIssue, ServiceSeverity};

    let (ws, mut rx) = Workspace::testing_stub();
    let found = ServiceIssue {
        severity: ServiceSeverity::Warning,
        message: "Claude Code status: degraded.".to_owned(),
    };
    let prober: ServiceStatusProber = {
        let found = found.clone();
        Box::new(move || {
            let found = found.clone();
            Box::pin(async move { Some(found) })
        })
    };

    assert!(ws.service_status().is_none(), "nothing has been probed yet");

    run_service_status_probe(
        std::sync::Arc::clone(&ws.service_status),
        ws.update_tx().clone(),
        prober,
    )
    .await;

    assert_eq!(
        ws.service_status(),
        Some(found),
        "the answer the probe found is the answer the read hands back",
    );
    assert!(
        matches!(
            rx.try_recv(),
            Ok(frame) if matches!(&*frame.update, SessionUpdate::ServiceStatus { .. })
        ),
        "and the one update that carried it still goes out",
    );
}

/// A seat can be held on a Slack draft, which the registry parks on a
/// reply exactly the way a permission or a question is parked - the
/// same shape, the same awaited answer, a different kind.
///
/// The record had no room for it, so a view that attached after the
/// draft landed could not read that one was waiting: a record named
/// for a category has to carry every member of it, or the name says
/// it is complete when it is not. A draft leads the list, which is the
/// precedence the read has always given it - it is held in its own
/// registry rather than in the session's pending set.
#[test]
fn a_parked_slack_draft_reads_back_as_the_third_kind() {
    let (ws, _rx) = Workspace::testing_stub();
    let seat = SessionSlot::from_str_for_test("a-draft");
    let draft = forge_primitives::slack::SlackDraft {
        id: uuid::Uuid::new_v4(),
        workspace: "acme".to_owned(),
        conversation: "C1".to_owned(),
        conversation_label: "acme".to_owned(),
        thread_ts: None,
        text: "hello".to_owned(),
        operation: forge_primitives::slack::SlackDraftOperation::Post,
        thread: None,
        tagged: Vec::new(),
    };
    let (_id, _decision) = ws.slack.register_slack_draft(&seat, draft);

    let asks = ws.pending_asks(&seat);
    assert_eq!(asks.len(), 1, "a parked draft reads back");
    assert!(
        matches!(asks[0], crate::protocol::PendingAsk::SlackDraft(_)),
        "and reads back as the kind it is",
    );
    assert!(
        asks[0].tool_id().is_none(),
        "a draft is answered by its own id, so it names no tool call",
    );
    assert!(
        ws.pending_asks(&SessionSlot::from_str_for_test("a-bystander")).is_empty(),
        "and a seat holding nothing is not handed another seat's draft",
    );

    // The draft leads a question parked beside it, which is what the
    // single read did before the list existed.
    let domain = ws.register_domain_session(seat.clone(), None);
    let (tx, _rx) = tokio::sync::oneshot::channel();
    domain.lock().pending_interactions.insert("a-call".to_owned(), testing::test_question(tx));
    assert!(
        matches!(ws.pending_asks(&seat)[0], crate::protocol::PendingAsk::SlackDraft(_)),
        "a draft answers first, ahead of the question waiting behind it",
    );
}

/// Working is a fact about the session rather than about who is looking,
/// so the read is slot-shaped and answers from the slot's own domain: an
/// orchestrator has background work too.
#[test]
fn working_is_read_from_the_slots_own_domain() {
    let (ws, _rx) = Workspace::testing_stub();
    let absent = SessionSlot::from_str_for_test("bg-absent");
    assert!(!ws.seat_working(&absent), "a slot with no domain session is not working");

    let live = SessionSlot::from_str_for_test("bg-live");
    let domain = ws.register_domain_session(live.clone(), None);
    assert!(!ws.seat_working(&live), "a fresh domain is not working");

    domain.lock().background_work = true;
    assert!(ws.seat_working(&live), "the read answers the slot's own domain");
    assert!(!ws.seat_working(&absent), "one slot's background work must not answer for another");
}

/// **A background-working seat reads Running on the rail, and a pending
/// ask still outranks it as Attention.** With the work gone, the ask alone
/// is not working: the seat reads Idle here and needs-you from `pending`.
#[test]
fn background_work_reads_running_and_a_pending_ask_still_reads_attention() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("bg-rail");
    let domain = ws.register_domain_session(key.clone(), None);

    domain.lock().background_work = true;
    assert_eq!(
        ws.session_activity(&key),
        L::Running,
        "background work alone reads Running from the lifecycle",
    );

    let (tx, _rx) = tokio::sync::oneshot::channel();
    domain.lock().pending_interactions.insert("a-call".to_owned(), testing::test_question(tx));
    assert_eq!(
        ws.session_activity(&key),
        L::Attention,
        "a pending ask over background work reads Attention",
    );

    domain.lock().background_work = false;
    assert_eq!(
        ws.session_activity(&key),
        L::Idle,
        "a pending ask alone is not working; the row draws needs-you from pending",
    );
}

/// The whole point of the field: a thread that finished its turn is
/// still `ThreadLiveness::Running`, so an orchestrator polling `agents__list`
/// used to have no way to tell it from one mid-turn.
#[test]
fn connected_thread_with_no_turn_in_flight_reports_idle() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("w-idle");
    ws.register_domain_session(key.clone(), None);
    let thread = entry("w-idle", ThreadLiveness::Running);

    assert_eq!(
        ws.thread_activity(&thread),
        L::Idle,
        "liveness Running with no turn in flight is idle, not working",
    );
}

/// **A turn that opens with the model's own output reads in flight.**
///
/// The wire header went idle while a thread was demonstrably working:
/// `turn_pending` is spent by the previous `Result` and
/// `session_state_changed` no longer arrives, so thinking and prose left
/// it false for 41 seconds (measured on the seat, 2026-10-09) while the
/// terminal showed the turn running. The model's own frames are the proof
/// a view reads; this is that reading on the wire's side.
#[test]
fn a_turn_opening_with_the_models_own_output_reads_in_flight() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("w-opening");
    let domain = ws.register_domain_session(key, None);
    let mut guard = domain.lock();

    // The previous turn's Result has landed, which is the state the header
    // was stuck in: the routed-prompt stamp is spent and nothing else has
    // said a turn is open.
    guard.turn_pending = false;
    assert!(!guard.turn_in_flight(), "precondition: nothing yet says a turn is open");

    guard.note_liveness(crate::domain_session::TurnLiveness::Working);
    assert!(guard.turn_in_flight(), "the model is producing output, so a turn is open");
}

/// **The mapping itself, not just the setter.**
///
/// The two tests above drive `note_liveness` directly, so they pin the
/// predicate and stop short of the fold that feeds it: deleting the
/// `ThinkingTokens` arm here leaves them both green while a turn that
/// opens with thinking regresses to the 41-second idle window the mirror
/// exists to close. This is the arm, so it is the one pinned.
#[test]
fn a_frame_that_proves_a_turn_maps_to_working() {
    let counter = forge_primitives::Message::ThinkingTokens {
        estimated_tokens: 40.0,
        estimated_tokens_delta: 40.0,
        uuid: "tokens-1".to_owned(),
        session_id: "s".to_owned(),
        extras: serde_json::Map::new(),
    };
    assert_eq!(
        crate::domain_session::liveness_of(&counter),
        Some(crate::domain_session::TurnLiveness::Working),
        "the model's own output opens a turn",
    );

    // A report ABOUT the turn is not a liveness signal, and
    // `session_state_changed` is the subtype to pin: it is the one the fold
    // already parses, so an arm reading it as "running" would otherwise
    // survive every test there is.
    let report = forge_primitives::Message::System {
        subtype: "session_state_changed".to_owned(),
        session_id: None,
        data: serde_json::Value::Null,
    };
    assert_eq!(
        crate::domain_session::liveness_of(&report),
        None,
        "a system report is not a liveness signal",
    );
}

/// The same mirror closes: a `Result` ends the turn the frames opened.
#[test]
fn a_result_closes_the_turn_the_frames_opened() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("w-closing");
    let domain = ws.register_domain_session(key, None);
    let mut guard = domain.lock();

    guard.note_liveness(crate::domain_session::TurnLiveness::Working);
    assert!(guard.turn_in_flight(), "precondition: the frames opened a turn");

    guard.note_liveness(crate::domain_session::TurnLiveness::Ended);
    assert!(!guard.turn_in_flight(), "the Result ended it");
}

/// Every state the derivation can land on, including the precedence
/// that matters: a pending interaction outranks the in-flight turn it
/// is blocking, otherwise the deadlock stays invisible.
#[test]
fn thread_activity_covers_every_derived_state() {
    let (ws, _rx) = Workspace::testing_stub();

    let with_domain = |name: &str, f: &dyn Fn(&mut DomainSession)| {
        let key = SessionSlot::from_str_for_test(name);
        let domain = ws.register_domain_session(key, None);
        f(&mut domain.lock());
        ws.thread_activity(&entry(name, ThreadLiveness::Running))
    };

    assert_eq!(
        with_domain("w-pending", &|d| d.turn_pending = true),
        L::Running,
        "turn_pending is the synchronous turn-start marker",
    );
    assert_eq!(
        with_domain("w-wire-running", &|d| {
            d.runtime_state = Some(forge_primitives::RuntimeSessionState::Running);
        }),
        L::Running,
        "the wire-confirmed Running state counts even before turn_pending",
    );
    // Unreachable today rather than merely untested: nothing in the
    // tree emits `requires_action`, and `session_state_changed`
    // itself appears in no recorded wire shape. Pinned so the
    // mapping is already right if the CLI ever sends it.
    assert_eq!(
        with_domain("w-wire-action", &|d| {
            d.runtime_state = Some(forge_primitives::RuntimeSessionState::RequiresAction);
        }),
        L::Attention,
        "RequiresAction is the CLI asking for a human, not a turn making progress",
    );
    assert_eq!(
        with_domain("w-blocked", &|d| {
            d.turn_pending = true;
            let (tx, _rx) = tokio::sync::oneshot::channel();
            d.pending_interactions.insert("tool-1".to_owned(), testing::test_permission(tx));
        }),
        L::Attention,
        "a pending interaction outranks the turn it is blocking",
    );

    // No DomainSession at all: the subprocess is gone even though the
    // registry still lists the thread.
    assert_eq!(ws.thread_activity(&entry("w-gone", ThreadLiveness::Running)), L::Sleeping);

    // Liveness that already answers the question passes straight
    // through - neither has a connected session to interrogate.
    assert_eq!(ws.thread_activity(&entry("w-spawning", ThreadLiveness::Spawning)), L::Spawning);
    assert_eq!(ws.thread_activity(&entry("w-failed", ThreadLiveness::Failed)), L::Failed);
}

/// Contract, not a reproduction: `Attention` is only ever truthful
/// while a turn is in flight, so a held slot without one reads
/// `Idle`. No production route is known to reach this state - it
/// pins the invariant, so a slot that outlives its turn can never
/// pin a thread at `Attention` for the life of the session.
#[test]
fn stranded_interaction_slot_on_an_idle_session_reports_idle() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("w-stranded");
    let domain = ws.register_domain_session(key, None);
    {
        let mut guard = domain.lock();
        // A held slot with no turn: the shape the invariant forbids.
        guard.turn_pending = false;
        let (tx, _rx) = tokio::sync::oneshot::channel();
        guard.pending_interactions.insert("tool-stranded".to_owned(), testing::test_permission(tx));
    }

    assert_eq!(
        ws.thread_activity(&entry("w-stranded", ThreadLiveness::Running)),
        L::Idle,
        "a held slot with no turn in flight is incoherent state, not a thread awaiting input",
    );
}

/// `activity` is derived by `thread_status_snapshot` - the
/// `agents__list` read path, the `agents__spawn` reply and a heal's
/// restarting `ThreadStatusChanged` use it - while
/// `ThreadEntry::to_status`, which the other event paths emit, leaves
/// it `None`.
#[test]
fn event_path_leaves_activity_none() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("w-both");
    ws.register_domain_session(key.clone(), None);
    let thread = entry("w-both", ThreadLiveness::Running);

    assert_eq!(thread.to_status().activity, None, "the event path derives no activity");
    assert_eq!(
        ws.thread_status_snapshot(&thread).activity,
        Some(L::Idle),
        "the read path always derives one",
    );
}
