//! The socket's recorded contract, replayed on every `just check` - no
//! server, no browser, no API cost.
//!
//! A field the server renames, or a frame it starts or stops sending, moves a
//! record and fails here instead of drawing a blank in a page whose own tests
//! are all green.
//!
//! **Two axes, and they fail differently.**
//!
//! - The FRAME census is one list per enum, expanded into both a `match` with
//!   no wildcard arm and the names the record is built from. One list rather
//!   than two, because two is how the record comes to state a wire name the
//!   server no longer sends while everything stays green - the failure this
//!   artifact exists for, one level up. A variant added, removed or renamed is
//!   a compile error before it is ever a failing test.
//! - The FIELD record is a path-and-key walk over encoded values. A renamed
//!   field moves a line in `chat.json`.
//!
//! **What this cannot see, stated rather than implied.** A payload is pinned
//! only for the frames sampled below, and the fields inside a variant nobody
//! samples are not pinned at all. `Task` and `CronEntry` have no fixture
//! behind them, which `wire.rs` counts and names on every run.
//!
//! **Nothing here reads the client.** The records say what the server emits;
//! whether a page reads those names is a reader comparing the two, not a
//! check. That comparison is the whole point of regenerating deliberately.
//!
//! **One dependency worth naming.** The wire names come from serde's own
//! unknown-variant error, which is a message serde formats rather than a
//! contract it promises. It fails closed: a parse that finds no
//! `expected one of` clause yields nothing, and the emptiness assertion
//! fires rather than the comparison passing against an empty set.
//!
//! **A SPLIT rename is the one naming change no name check here can read.**
//! serde can name a variant one way on the way out and another on the way
//! in, and the probe asks the deserialize side while the record is built
//! from Rust names - so the record would state a tag the server does not
//! send, green, and a client reading what serde WRITES draws blank. Only the
//! sampled frames catch it, for their own payloads. `assert_no_split_renames`
//! asserts the shape is absent from both sources carrying these enums - and
//! from `messages.rs`, which carries none of them and is scanned for the chat
//! payload's sake - which is complete for it.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use forge_dictate::ModelFacts;
use forge_primitives::document::DocumentHandOffEnding;
use forge_primitives::{Message, SessionSlot};
use forge_sdk::transport::codec::{DecodedLine, decode_dispatch};
use forge_server::transport::PROTOCOL_VERSION;
use forge_server::transport::envelope::{
    ClientMessage, ClientSettings, DispatchPageState, ServerMessage, SnapshotPush, Subject,
};
use forge_server::transport::wire::{
    ArchivedWire, OutdatedReasonWire, ProjectArchivedWire, ProjectIdentity, ReviewedThreadWire,
    StreamVersion, ThreadResolutionWire, TurnWire,
};
use forge_server::{Command, SessionUpdate};
use forge_workspace::DictateModelState;
use forge_workspace::catalogue::{CatalogueJoin, DictateModelsSnapshot, InUseModel, SpeedFact};
use forge_workspace::install::ActiveFrom;
use forge_workspace::tts::SpeakingStatus;
use serde_json::{Value, json};

/// A variant's wire name under `rename_all = "snake_case"`.
fn wire_name(rust_name: &str) -> String {
    let mut out = String::with_capacity(rust_name.len() + 4);
    for (at, ch) in rust_name.char_indices() {
        if ch.is_ascii_uppercase() {
            if at > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// The census: **one list per enum, expanded twice.**
///
/// Two lists is how this drifts, and it is the failure the artifact exists
/// for, so there is one. The same invocation emits the `match` the compiler
/// checks and the `&[&str]` the record is built from, which means a variant
/// the server renames has to be fixed in exactly one place and both move
/// together. A `match` with no wildcard arm makes a variant ADDED or REMOVED
/// a compile error, and a pattern naming a variant that no longer exists is
/// one too, so the list cannot disagree with the enum in either direction.
/// `stringify!` makes the names the variants' own rather than retyped.
///
/// **The list is in declaration order, and that is load-bearing.** serde
/// reports the names it accepts in the order the variants are declared, and
/// `assert_serde_names!` compares the two as a SEQUENCE rather than a set:
/// a set cannot see two variants swapping names with each other, which
/// leaves the record stating the opposite of what the server sends. Each
/// entry carries its own kind, because a tuple variant needs a different
/// pattern and an interleaved list is the only way to keep the order.
macro_rules! census {
    ($enum:ident,
     [$($v:ident $kind:ident),* $(,)?],
     $census:ident, $names:ident) => {
        census!(@arms $enum, $census; [] $($v $kind,)*);

        const $names: &[&str] = &[ $( stringify!($v), )* ];
    };

    // The arms are accumulated here rather than written in place, so one
    // interleaved list can carry both kinds: a struct variant and a tuple
    // variant need different patterns, and a `match` cannot be handed a
    // choice of pattern by a nested macro.
    (@arms $enum:ident, $census:ident; [$($arms:tt)*]) => {
        fn $census(value: &$enum) -> &'static str {
            match value {
                $($arms)*
            }
        }
    };
    (@arms $enum:ident, $census:ident; [$($arms:tt)*] $v:ident struct, $($rest:tt)*) => {
        census!(@arms $enum, $census;
            [$($arms)* $enum::$v { .. } => stringify!($v),] $($rest)*);
    };
    (@arms $enum:ident, $census:ident; [$($arms:tt)*] $v:ident tuple, $($rest:tt)*) => {
        census!(@arms $enum, $census;
            [$($arms)* $enum::$v(..) => stringify!($v),] $($rest)*);
    };
    (@arms $enum:ident, $census:ident; [$($arms:tt)*] $v:ident unit, $($rest:tt)*) => {
        census!(@arms $enum, $census;
            [$($arms)* $enum::$v => stringify!($v),] $($rest)*);
    };
}

/// The wire names serde will accept, read out of the error it raises for a
/// tag no variant carries.
///
/// Each name arrives backticked, and the last one carries the error's own
/// position after it, so the token between the backticks is what is taken.
/// **serde spells the list two ways**: "one of" above two variants, and
/// "a or b" at exactly two - so both separators are read, and a two-variant
/// enum (a resolution and its reason) is not silently compared against
/// nothing. A parse that found nothing returns empty rather than a junk
/// name, and the caller fails on that rather than comparing against an
/// empty set.
fn serde_names(error: &str) -> Vec<String> {
    let Some((_, listed)) = error.split_once("expected ") else {
        return Vec::new();
    };
    let listed = listed.strip_prefix("one of ").unwrap_or(listed);
    listed
        .split(", ")
        .flat_map(|piece| piece.split(" or "))
        .filter_map(|piece| {
            let piece = piece.trim().trim_start_matches('`');
            piece.split_once('`').map(|(name, _)| name.to_owned())
        })
        .collect()
}

/// Assert that the sources carrying these enums hold no SPLIT renaming.
///
/// **This is the one naming change every other check in this file is blind
/// to.** serde can name a variant one way on the way out and another on the
/// way in - `#[serde(rename(serialize = "a", deserialize = "b"))]`, or the
/// same split on a container's `rename_all`. The accepted-name probe asks
/// serde's DESERIALIZE side, because that is the side its error comes from;
/// the record is built from Rust names. So a split rename leaves the record
/// stating a tag the server does not send, green, and a client - which reads
/// what serde WRITES - draws blank.
///
/// The sampled frames catch it for their own payloads and nothing else
/// does, so the shape is asserted against the source instead, which is
/// complete for it. Whitespace is stripped first, because
/// `rename ( serialize` is the same attribute.
fn assert_no_split_renames() {
    const SPLIT: &[&str] = &[
        "rename(serialize",
        "rename_all(serialize",
        "rename(deserialize",
        "rename_all(deserialize",
    ];
    for (name, source) in [
        ("envelope.rs", include_str!("../../forge-server/src/transport/envelope.rs")),
        ("wire.rs", include_str!("../../forge-server/src/transport/wire.rs")),
        ("protocol.rs", include_str!("../../forge-workspace/src/protocol.rs")),
        ("messages.rs", include_str!("../../forge-primitives/src/messages.rs")),
        ("document.rs", include_str!("../../forge-primitives/src/document.rs")),
    ] {
        let flat: String = source.chars().filter(|ch| !ch.is_whitespace()).collect();
        for pattern in SPLIT {
            assert!(
                !flat.contains(pattern),
                "{name} carries a `{pattern}` renaming, which names a wire value one way on the \
                 way out and another on the way in. The record is built from Rust names and the \
                 serde probe asks the deserialize side, so the record would state a tag the \
                 server does not send while every check here passed."
            );
        }
    }
}

/// Assert that the names this record carries are the names serde accepts,
/// **in the same order**.
///
/// **`wire_name(stringify!(Variant))` is an assumption**, not a reading: it
/// says a variant's wire name is its Rust name under `rename_all`. For a
/// while the only check on it was the eleven variants a sample is built for,
/// which left the rest stating a tag the server might not send - and a
/// variant-level `#[serde(rename)]` produced exactly that, green, with a
/// regeneration that diffed clean because both sides used the same
/// assumption.
///
/// **The comparison is a sequence, not a set.** The error names the tags
/// serde accepts without saying which variant each belongs to, so a set
/// cannot see two variants swapping names with each other - and a swap is
/// the one attack that leaves the record stating the opposite of what the
/// server sends while every name in it is a real one. serde lists them in
/// declaration order, so each census list is kept in that order.
///
/// **A failure here is one of two things**, and the message says so: a name
/// moved, or the census list is out of declaration order. Reordering the
/// list to clear the message is the one repair that would lose the check.
macro_rules! assert_serde_names {
    ($probe:expr, $enum:ty, $names:expr) => {{
        let Err(error) = serde_json::from_str::<$enum>($probe) else {
            panic!("{}: a tag no variant carries decoded", stringify!($enum));
        };
        let accepted = serde_names(&error.to_string());
        assert!(
            !accepted.is_empty(),
            "{}: serde named no variant, so this comparison proved nothing",
            stringify!($enum)
        );
        let recorded: Vec<String> = $names.iter().map(|name| wire_name(name)).collect();
        assert_eq!(
            accepted,
            recorded,
            "{}: the wire names serde accepts are not the ones this record carries, in the \
             order it carries them, so the record states a tag the server does not send. \
             Either a name moved, or this census list is out of the enum's declaration order \
             - reordering the list to silence this is the repair that loses the check.",
            stringify!($enum)
        );
    }};
}

census!(ServerMessage,
    [
        Pong unit,
        Settings struct,
        Greeting struct, Snapshot struct, Patch struct, Update struct, Page struct,
        SettledTurns struct,
        SeatFrames struct,
        CommitDiff struct, FileContent struct, Reply struct,
        BrowserView struct, TerminalView struct, TerminalControl struct,
        BrowserNavState struct, BrowserSurfaceFailed struct,
        BrowserTabs struct,
        BrowserFileDialog struct, BrowserDownload struct,
        Error struct,
        DocumentRead struct,
        DispatchPage struct,
        DispatchFrame struct,
    ],
    server_message_census, SERVER_MESSAGE_VARIANTS);

census!(DocumentHandOffEnding,
    [
        Approve struct, Feedback struct, NotNow unit, Abandoned unit,
    ],
    document_hand_off_ending_census, DOCUMENT_HAND_OFF_ENDING_VARIANTS);

census!(ThreadResolutionWire,
    [
        Placed struct, Outdated struct,
    ],
    thread_resolution_census, THREAD_RESOLUTION_VARIANTS);

census!(OutdatedReasonWire,
    [
        Gone unit, Ambiguous struct,
    ],
    outdated_reason_census, OUTDATED_REASON_VARIANTS);

census!(Subject,
    [Home struct, Board struct, Archived struct, Session tuple, Usage struct, DictateModels struct,
     Dictate struct],
    subject_census, SUBJECT_VARIANTS);

census!(SessionUpdate,
    [
        Spawning struct, Connected struct, CallOutput struct,
        SessionReplaced struct, Handoff struct, MachineTurn struct,
        ConnectionFailed struct, Releasing struct,
        Notice struct,
        SetModeFailed struct, SetModelFailed struct,
        PermissionRequest struct, QuestionRequest struct, PendingInteractionResolved struct,
        McpOperationError struct, TurnComplete struct, TurnCancelled struct, TurnError struct,
        ChatAppended struct, HookObservation struct,
        ForgeAccountIdentity struct, DictateOverrides struct,
        ContextUsageSnapshot struct, McpSnapshot struct,
        ProcessesChanged struct, MonitorsChanged struct, BackgroundTasksChanged struct,
        WorkChanged struct, TasksChanged struct, TaskDetail struct, CronSchedulesChanged struct,
        ConnectorSubscriptionsChanged struct,
        SlashCommandsChanged struct, SubagentsChanged struct,
        SubagentCardsChanged struct, FileIndexChanged struct,
        ServiceStatus struct, CatalogLoaded struct,
        AccountsChanged struct,
        ThreadStatusChanged struct,
        PeerEnvelopeAppended struct,
        GotifyNotificationAppended struct,
        SlackMessageAppended struct, SlackPostPending struct, SlackDraftResolved struct,
        BrowserHandOffPending struct, BrowserHandOffResolved struct,
        TerminalHandOffPending struct, TerminalHandOffResolved struct, TerminalChanged struct,
        PromptQueued struct, PromptLifecycle struct,
        PromptCancelResolved struct,
        ReviewActivityNotice struct, ReviewsChanged struct, DictateAvailability struct,
        DictateStarted struct, DictateLevel struct, DictateTranscribing struct,
        DictateProgress struct, DictateEnded struct,
        DictateModelsChanged struct,
        DocumentHandOffPending struct, DocumentHandOffResolved struct,
        SettingsWritePending struct, SettingsWriteResolved struct,
        VaultAskPending struct, VaultBatchAskPending struct, VaultAskResolved struct,
        BiometricEnrolmentsChanged struct, VaultRotated struct, VaultLockChanged struct,
        VoiceAudio struct, VoiceModeState struct, DispatchElided struct,
    ],
    session_update_census, SESSION_UPDATE_VARIANTS);

census!(Command,
    [
        Prompt struct, PromptUnder struct, Cancel struct, CancelQueuedPrompt struct,
        ReadCallOutput struct, SetMode struct, SetModel struct,
        NewSession struct,
        ResumeSession struct, Handoff struct, RespondPermission struct, RespondSlackPost struct,
        RespondBrowserHandOff struct,
        RespondTerminalHandOff struct,
        AnswerDocumentHandOff struct,
        RespondSettingsWrite struct,
        RespondVaultAsk struct,
        BiometricEnrol struct, BiometricRewrite struct, BiometricRelease struct,
        BiometricRevoke struct,
        VaultLock unit, VaultEnrolmentMaterial struct, VaultUnlock struct,
        RespondQuestion struct, SetDictateOverride struct, ResetDictateOverrides struct,
        SpawnProject struct,
        TaskVerdict struct, TaskAnswer struct, TaskAck struct, TaskSnooze struct,
        BoardSeen struct, TaskRank struct, TaskAssign struct,
        TaskCreate struct, TaskMove struct, TaskReopen struct, TaskReserve struct,
        TaskRestore struct, TaskDetail struct,
        DeliverPeerPrompt struct,
        SpawnThread struct, CloseThread struct, DespawnThread struct,
        DeliverThreadPrompt struct, DeliverThreadPromptToOrchestrator struct,
        DeliverGotifyMessage struct, DictateStream struct,
        DictateStop struct,
        SetReviewThreadStatus struct,
        CloseSession struct, UpsertReviewThread struct, DeleteReviewThread struct,
        SubmitReview struct,
        VoiceMode struct,
        FileUploadBegin struct, FileUploadResume struct, FileUploadEnd struct,
    ],
    command_census, COMMAND_VARIANTS);

// What a client sends. Easy to leave out and it crosses the socket: the
// client writes these tags by hand, so a rename here fails nothing until the
// command does nothing when it is pressed.
census!(ClientMessage,
    [
        Ping unit,
        Subscribe struct, Unsubscribe struct, Showing struct, VaultEnrolmentClaim struct,
        Command struct, More struct,
        SeatRange struct,
        CommitDiff struct,
        BrowserView struct,
        BrowserViewPage struct,
        BrowserFileAnswer struct,
        BrowserDetach unit,
        TerminalView struct,
        TerminalDetach unit,
        TerminalResize struct,
        TerminalPause struct,
        TerminalControl struct,
        TerminalClose struct,
        BrowserInput struct,
        BrowserControl struct,
        BrowserNav struct,
        BrowserResize struct,
        BrowserTabs struct,
        DocumentRead struct,
        FileContent struct,
        ClientPerf struct,
        CallOutputWatch struct,
        Dispatch struct,
        WatchDispatch struct,
    ],
    client_message_census, CLIENT_MESSAGE_VARIANTS);

/// **The client writes `ping` by hand, and the literal is the cross-side
/// pin.** The census compares serde's names against this record, and both
/// move together under a rename - but the page's frame is a hand-written
/// literal, so a server that renamed the variant would refuse every probe as a
/// message it does not know while every check here stayed green. Pinned both
/// ways: what the server writes, and that the page's exact frame decodes back.
#[test]
fn the_client_writes_ping_as_its_name() {
    assert_eq!(
        serde_json::to_value(ClientMessage::Ping).expect("the probe encodes"),
        json!({ "kind": "ping" }),
        "a probe no longer crosses as the ping tag"
    );
    let decoded: ClientMessage =
        serde_json::from_str(r#"{"kind":"ping"}"#).expect("the page's probe frame parses");
    assert!(
        matches!(decoded, ClientMessage::Ping),
        "the page's probe frame decoded as {decoded:?}",
    );
}

/// **A unit command crosses as its own name, and the client writes that
/// name.** The client sends `vault_lock` as a bare string - a unit variant
/// is the core's string form a client sends - so both halves are pinned:
/// what the core writes for the variant, and that the exact frame the
/// client hands the socket decodes back to it. A server that stopped
/// accepting the string form would refuse the frame as a message it does
/// not know, and the lock would do nothing when it is pressed with nothing
/// on either side saying so.
#[test]
fn a_unit_command_crosses_as_its_name() {
    assert_eq!(
        serde_json::to_value(Command::VaultLock).expect("the variant encodes"),
        json!("vault_lock"),
        "a unit command no longer crosses as its own name"
    );

    let frame = json!({
        "kind": "command",
        "command": "vault_lock",
        "reply_to": null,
    });
    let message: ClientMessage =
        serde_json::from_value(frame).expect("the frame the client writes parses");
    let ClientMessage::Command { command, reply_to } = message else {
        panic!("a command frame decoded as {message:?}");
    };
    assert!(matches!(*command, Command::VaultLock), "decoded as {command:?}");
    assert!(reply_to.is_none(), "the lock answers through no reply");
}

/// **The review commands a page writes by hand cross as their own names.**
/// The review page builds these three frames itself (`review/write.ts`), so
/// both halves are pinned for each: what the core writes for the variant,
/// and that the exact frame the page hands the socket decodes back to it. A
/// rename on either side fails nothing until the button does nothing when
/// it is pressed, with nothing on either side saying so.
#[test]
fn the_review_commands_cross_as_their_names() {
    use forge_primitives::review::{
        ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
    };

    let slot = SessionSlot::orchestrator("TestOrg", "proj");
    let thread = ReviewThread {
        id: "t1".to_owned(),
        anchor: ReviewAnchor {
            path: "src/a.rs".to_owned(),
            side: ReviewSide::New,
            line: 4,
            content_hash: 12_051_066_714_322_805_831,
            context: vec!["ctx".to_owned()],
            base_ref: "main".to_owned(),
            html: None,
        },
        comments: vec![ReviewComment {
            author: ReviewAuthor::User,
            text: "why this?".to_owned(),
            at: String::new(),
            review_id: None,
        }],
        status: ReviewStatus::Open,
        created_at: String::new(),
        updated_at: String::new(),
        commit: None,
    };

    let frame = |command: serde_json::Value, reply_to: serde_json::Value| json!({ "kind": "command", "command": command, "reply_to": reply_to });

    // What the core writes for each variant, under its own name.
    let written = serde_json::to_value(Command::UpsertReviewThread {
        project: "proj".to_owned(),
        branch: "b".to_owned(),
        thread: thread.clone(),
        origin: Some(slot.clone()),
        sent_words: Some("why this?".to_owned()),
        respond: None,
    })
    .expect("the variant encodes");
    assert!(written.get("upsert_review_thread").is_some(), "upsert: {written}");
    let written = serde_json::to_value(Command::SubmitReview {
        project: "proj".to_owned(),
        branch: "b".to_owned(),
        summary: Some("pass".to_owned()),
        thread_ids: vec!["t1".to_owned()],
        origin: slot.clone(),
        respond: None,
    })
    .expect("the variant encodes");
    assert!(written.get("submit_review").is_some(), "submit: {written}");
    let written = serde_json::to_value(Command::SetReviewThreadStatus {
        project: "proj".to_owned(),
        branch: "b".to_owned(),
        thread_id: "t1".to_owned(),
        status: ReviewStatus::Resolved,
    })
    .expect("the variant encodes");
    assert!(written.get("set_review_thread_status").is_some(), "status: {written}");

    // And the exact frames the page hands the socket decode back.
    let upsert = frame(
        json!({
            "upsert_review_thread": {
                "project": "proj",
                "branch": "b",
                "thread": serde_json::to_value(&thread).expect("the thread encodes"),
            }
        }),
        json!(7),
    );
    let message: ClientMessage =
        serde_json::from_value(upsert).expect("the frame the review page writes parses");
    let ClientMessage::Command { command, reply_to } = message else {
        panic!("a command frame decoded as {message:?}");
    };
    match *command {
        Command::UpsertReviewThread { project, branch, thread: held, .. } => {
            assert_eq!(project, "proj");
            assert_eq!(branch, "b");
            assert_eq!(held.id, "t1");
            assert_eq!(reply_to, Some(7), "the upsert answers through a reply");
        }
        other => panic!("an upsert decoded as {other:?}"),
    }

    let submit = frame(
        json!({
            "submit_review": {
                "project": "proj",
                "branch": "b",
                "summary": "pass",
                "thread_ids": ["t1"],
                "origin": serde_json::to_value(&slot).expect("the slot encodes"),
            }
        }),
        json!(8),
    );
    let message: ClientMessage =
        serde_json::from_value(submit).expect("the frame the review page writes parses");
    let ClientMessage::Command { command, reply_to } = message else {
        panic!("a command frame decoded as {message:?}");
    };
    match *command {
        Command::SubmitReview { thread_ids, summary, .. } => {
            assert_eq!(thread_ids, vec!["t1".to_owned()]);
            assert_eq!(summary.as_deref(), Some("pass"));
            assert_eq!(reply_to, Some(8), "the submit answers through a reply");
        }
        other => panic!("a submit decoded as {other:?}"),
    }

    let status = frame(
        json!({
            "set_review_thread_status": {
                "project": "proj",
                "branch": "b",
                "thread_id": "t1",
                "status": "Resolved",
            }
        }),
        json!(null),
    );
    let message: ClientMessage =
        serde_json::from_value(status).expect("the frame the review page writes parses");
    let ClientMessage::Command { command, reply_to } = message else {
        panic!("a command frame decoded as {message:?}");
    };
    match *command {
        Command::SetReviewThreadStatus { thread_id, status, .. } => {
            assert_eq!(thread_id, "t1");
            assert_eq!(status, ReviewStatus::Resolved);
            assert!(reply_to.is_none(), "a status change rides the subscription, not a reply");
        }
        other => panic!("a status change decoded as {other:?}"),
    }

    let written = serde_json::to_value(Command::DeleteReviewThread {
        project: "proj".to_owned(),
        branch: "b".to_owned(),
        thread_id: "t1".to_owned(),
        respond: None,
    })
    .expect("the variant encodes");
    assert!(written.get("delete_review_thread").is_some(), "delete: {written}");
    let delete = frame(
        json!({
            "delete_review_thread": {
                "project": "proj",
                "branch": "b",
                "thread_id": "t1",
            }
        }),
        json!(9),
    );
    let message: ClientMessage =
        serde_json::from_value(delete).expect("the frame the review cards write parses");
    let ClientMessage::Command { command, reply_to } = message else {
        panic!("a command frame decoded as {message:?}");
    };
    match *command {
        Command::DeleteReviewThread { project, branch, thread_id, .. } => {
            assert_eq!(project, "proj");
            assert_eq!(branch, "b");
            assert_eq!(thread_id, "t1");
            assert_eq!(reply_to, Some(9), "the delete answers through a reply");
        }
        other => panic!("a delete decoded as {other:?}"),
    }
}

/// Where the records live, named by the protocol the server speaks rather
/// than by a literal: a version bump looks for a directory that is not there
/// and fails, which is the right answer for a client that would refuse to
/// connect anyway.
fn record_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("baselines")
        .join("socket")
        .join(PROTOCOL_VERSION.to_string())
}

fn record_path(name: &str) -> PathBuf {
    record_dir().join(name)
}

/// **The protocol history's archive is real.** Every `baselines/socket/<N>/`
/// path the version paragraphs in `transport.rs` name must exist: a bump
/// files its record beside the older ones and leaves them where they are,
/// and a rename that replaces one leaves a reader of an older wire with
/// nothing to consult. A record may be composed (v57's is v56 plus the
/// v57-only surface) since no v57 binary shipped.
#[test]
fn every_socket_record_the_protocol_history_names_exists() {
    let history = include_str!("../../../crates/forge-server/src/transport.rs");
    let root =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("baselines").join("socket");
    let mut named = Vec::new();
    let mut rest = history;
    while let Some(at) = rest.find("baselines/socket/") {
        rest = &rest[at + "baselines/socket/".len()..];
        let version: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !version.is_empty() {
            named.push(version);
        }
    }
    assert!(
        named.iter().any(|version| version == &PROTOCOL_VERSION.to_string()),
        "the protocol history names the current version v{PROTOCOL_VERSION}",
    );
    assert!(named.iter().any(|version| version == "44"), "the history names no v44 record");
    assert!(named.iter().any(|version| version == "45"), "the history names no v45 record");
    assert!(named.iter().any(|version| version == "46"), "the history names no v46 record");
    for version in named {
        for record in ["chat.json", "frames.json"] {
            let path = root.join(&version).join(record);
            assert!(
                path.is_file(),
                "baselines/socket/{version}/{record} is named by the protocol history but missing",
            );
        }
    }
}

/// Every wire path in `value`, with the key set at each object.
///
/// Keys and paths only, never a value, so nothing a fixture legitimately
/// moves - a temp path, a clock reading, a pid - can reach a record.
#[derive(Default)]
struct Shape {
    paths: BTreeMap<String, BTreeSet<String>>,
    nulls: BTreeSet<String>,
    empty_arrays: BTreeSet<String>,
}

/// Whether a JSON key is a field name rather than a value.
///
/// serde writes a struct's field as an identifier whatever `rename_all` does
/// to its case, so anything else - a model name, the text of a question used
/// as a map key - is content. A record that kept one would move when the
/// content moved: a new model in a recaptured baseline, a reworded question,
/// neither of which is a shape change.
fn is_field_name(key: &str) -> bool {
    let mut chars = key.chars();
    let first = chars.next();
    matches!(first, Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Shape {
    fn record(&mut self, value: &Value, path: &str) {
        match value {
            Value::Object(fields) => {
                for (key, held) in fields {
                    if is_field_name(key) {
                        self.paths.entry(path.to_owned()).or_default().insert(key.clone());
                        if held.is_null() {
                            self.nulls.insert(format!("{path}/{key}"));
                        }
                        self.record(held, &format!("{path}/{key}"));
                    } else {
                        // A map keyed by content: the keys are not the
                        // shape, the values' own keys are.
                        self.record(held, &format!("{path}{{}}"));
                    }
                }
            }
            Value::Array(items) => {
                if items.is_empty() {
                    self.empty_arrays.insert(format!("{path}[]"));
                }
                for item in items {
                    self.record(item, &format!("{path}[]"));
                }
            }
            _ => {}
        }
    }

    fn keys(&self) -> usize {
        self.paths.values().map(BTreeSet::len).sum()
    }

    fn paths(&self) -> usize {
        self.paths.len()
    }
}

/// The tag of an externally-tagged value: its name alone for a unit variant,
/// otherwise the single key around its payload.
fn external_tag(encoded: &Value) -> String {
    match encoded {
        Value::String(name) => name.clone(),
        Value::Object(fields) => fields
            .keys()
            .next()
            .expect("an externally tagged variant is a name around its value")
            .clone(),
        other => panic!("not an externally tagged variant: {other}"),
    }
}

/// Representative stream-json wire frames for the chat payload record,
/// owned here rather than captured from an external CLI: the socket
/// re-sends the decoded `Message` unchanged inside `chat_appended`, so
/// this pins the key set a fold sees for every documented wire variant of
/// `Message` in `crates/forge-primitives/src/messages.rs` (only the
/// forward-compat `Unknown` fallback is absent, because deserialization
/// never produces it): the system init, status, commands_changed,
/// compact_boundary, notification, permission_denied, vcs_state_changed,
/// code_change_published and hook frames; the task lifecycle
/// (task_started, task_updated, task_progress, task_notification) and
/// background_tasks_changed; thinking_tokens, turn_duration, tool_progress,
/// rate_limit_event, command_lifecycle and stream_event; the result and
/// error frames; and rich assistant and user content with their tool-use
/// results (the `subagent_stats` and `toolStats` fields ride the result and
/// user samples). The floor in this file guards the record's path and key
/// counts against a dropped sample.
const CHAT_SAMPLES: &[&str] = &[
    r#"{"type":"system","subtype":"hook_started","hook_id":"h1","hook_name":"SessionStart:startup","hook_event":"SessionStart","uuid":"u2","session_id":"s"}"#,
    r#"{"type":"system","subtype":"init","session_id":"s","cwd":"/tmp","tools":["Edit","Read"],"mcp_servers":[],"model":"claude-opus-5","permissionMode":"default","apiKeySource":"ANTHROPIC_API_KEY"}"#,
    r#"{"type":"assistant","message":{"id":"m1","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":5,"output_tokens":3,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}},"session_id":"s","parent_tool_use_id":null}"#,
    r#"{"type":"assistant","message":{"id":"m2","role":"assistant","model":"claude-opus-5","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"ls","description":"List files"}}],"stop_reason":"tool_use","stop_sequence":null,"usage":{"input_tokens":5,"output_tokens":3,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}},"session_id":"s","parent_tool_use_id":null}"#,
    r#"{"type":"user","message":{"role":"user","content":"hello"},"session_id":"s","parent_tool_use_id":null,"uuid":"p1"}"#,
    r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"ok"}]},"session_id":"s","parent_tool_use_id":null,"tool_use_result":{"stdout":"ok"}}"#,
    r#"{"type":"result","subtype":"success","duration_ms":42,"duration_api_ms":30,"is_error":false,"num_turns":1,"session_id":"s","total_cost_usd":0.0001,"usage":{"input_tokens":5,"output_tokens":3,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
    r#"{"type":"stream_event","uuid":"u1","session_id":"s","event":{"type":"message_start"}}"#,
    r#"{"type":"command_lifecycle","command_uuid":"p1","state":"queued","uuid":"e1","session_id":"s"}"#,
    // System init with every field family the CLI reports on the wire.
    r#"{"type":"system","subtype":"init","cwd":"/tmp","session_id":"s","tools":["Bash","Read"],"mcp_servers":[{"name":"probe","status":"connected","source":"sdk"}],"model":"claude-opus-5","permissionMode":"default","slash_commands":["review"],"terminal_slash_commands":["doctor"],"apiKeySource":"none","claude_code_version":"2.1.280","output_style":"default","agents":["general-purpose"],"skills":["workflow-authoring"],"plugins":[{"name":"gopls-lsp","path":"/tmp/plugins/gopls-lsp","source":"gopls-lsp@claude-plugins-official","version":"1.0.0"}],"plugin_errors":[{"plugin":"pensive@claude-night-market","type":"dependency-unsatisfied","message":"Dependency gauntlet is not installed"}],"capabilities":["interrupt_receipt_v1"],"analytics_disabled":true,"product_feedback_disabled":true,"uuid":"u3","memory_paths":{"auto":"/tmp/memory/"},"messaging_socket_path":"/tmp/cc.sock","fast_mode_state":"off","fast_mode_disabled_reason":"sdk_opt_in_required"}"#,
    // System command reload, compaction, status and stop-hook summary.
    r#"{"type":"system","subtype":"commands_changed","commands":[{"name":"review","description":"Review the diff","argumentHint":"[pr]","aliases":["rv"],"builtin":true}],"uuid":"u4","session_id":"s"}"#,
    r#"{"type":"system","subtype":"compact_boundary","session_id":"s","uuid":"u5","compact_metadata":{"trigger":"manual","pre_tokens":13590,"post_tokens":2706,"cumulative_dropped_tokens":10884,"duration_ms":43226,"preserved_segment":{"head_uuid":"h1","anchor_uuid":"a1","tail_uuid":"t1"},"preserved_messages":{"anchor_uuid":"a1","uuids":["u1"],"all_uuids":["u1"]}},"logical_parent_uuid":"p1"}"#,
    r#"{"type":"system","subtype":"status","status":null,"compact_result":"success","permissionMode":"default","session_id":"s","uuid":"u6"}"#,
    r#"{"type":"system","subtype":"stop_hook_summary","hookCount":1,"hookInfos":[{"command":"echo ok","durationMs":4}],"hookErrors":["hook failed"],"hookAdditionalContext":[],"preventedContinuation":false,"stopReason":"","hasOutput":true,"level":"suggestion","toolUseID":"tu1","parent_tool_use_id":null,"session_id":"s","uuid":"u7"}"#,
    // Hook progress and response frames.
    r#"{"type":"system","subtype":"hook_progress","hook_id":"h1","hook_name":"SessionStart:startup","hook_event":"SessionStart","stdout":"out","stderr":"err","output":"out","uuid":"u12","session_id":"s"}"#,
    r#"{"type":"system","subtype":"hook_response","hook_id":"h1","hook_name":"SessionStart:startup","hook_event":"SessionStart","outcome":"success","exit_code":0,"output":"out","stdout":"out","stderr":"err","uuid":"u13","session_id":"s"}"#,
    // System notices and state changes.
    r#"{"type":"system","subtype":"notification","key":"stop-hook-error","text":"Stop hook error occurred","priority":"immediate","session_id":"s","uuid":"u8"}"#,
    r#"{"type":"system","subtype":"permission_denied","tool_name":"Bash","tool_use_id":"tu2","decision_reason_type":"other","decision_reason":"Contains simple_expansion","message":"Contains simple_expansion","uuid":"u9","session_id":"s"}"#,
    r#"{"type":"system","subtype":"vcs_state_changed","kind":"commit","branch":"main","cwd":"/tmp/repo","uuid":"u10","session_id":"s"}"#,
    r#"{"type":"system","subtype":"code_change_published","provider":"github","url":"https://github.com/example/example/pull/123","repo":"example/example","identifier":"123","action":"created","branch":"main","uuid":"u11","session_id":"s"}"#,
    // Background tasks and the sub-agent task lifecycle.
    r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"t1","task_type":"local_bash","description":"sleep 30"}],"uuid":"u14","session_id":"s"}"#,
    r#"{"type":"system","subtype":"task_started","task_id":"t1","tool_use_id":"tu1","description":"Run slow counting bash loop","subagent_type":"general-purpose","is_backgrounded":true,"spawn_depth":1,"task_type":"local_agent","workflow_name":"ping-pong","prompt":"Run a loop","uuid":"u15","session_id":"s"}"#,
    r#"{"type":"system","subtype":"task_updated","task_id":"t1","patch":{"status":"killed","end_time":1790162601791},"uuid":"u16","session_id":"s"}"#,
    r#"{"type":"system","subtype":"task_progress","task_id":"t1","tool_use_id":"tu1","description":"PingPong: ping","usage":{"total_tokens":11046,"tool_uses":0,"duration_ms":987},"last_tool_name":"ping","summary":"Fan out two agents","subagent_type":"workflow","workflow_progress":[{"type":"workflow_phase","index":1,"title":"PingPong"},{"type":"workflow_agent","index":1,"label":"ping","phaseIndex":1,"phaseTitle":"PingPong","agentId":"a1","model":"deepseek-v4.1-flash","state":"done","startedAt":1790163761252,"queuedAt":1790163761251,"attempt":1,"promptPreview":"Return ping","promptFramed":true,"lastProgressAt":1790163761300,"resultPreview":"\"ping\"","tokens":12,"toolCalls":1,"durationMs":100}],"uuid":"u17","session_id":"s"}"#,
    r#"{"type":"system","subtype":"task_notification","task_id":"t1","status":"completed","output_file":"/tmp/out.txt","summary":"done","uuid":"u18","session_id":"s","tool_use_id":"tu1","usage":{"total_tokens":11046,"tool_uses":0,"duration_ms":987}}"#,
    // Thinking-token estimate and tool-progress heartbeat frames.
    r#"{"type":"system","subtype":"thinking_tokens","estimated_tokens":50,"estimated_tokens_delta":50,"session_id":"s","uuid":"u19","user_message_uuid":"p1"}"#,
    r#"{"type":"tool_progress","tool_use_id":"call_1-heartbeat-0","tool_name":"Bash","parent_tool_use_id":"call_1","elapsed_time_seconds":30,"heartbeat":true,"session_id":"s","uuid":"u20"}"#,
    // Rate-limit snapshot with both unified windows.
    r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1790168400,"rateLimitType":"five_hour","overageStatus":"allowed","overageResetsAt":1790812800,"isUsingOverage":false,"unifiedWindows":{"five_hour":{"utilization":0.51,"resetsAt":1790168400},"seven_day":{"utilization":0.08,"resetsAt":1790179200}}},"uuid":"u21","session_id":"s"}"#,
    // Assistant envelope with every content block family and tool input key.
    r#"{"type":"assistant","message":{"id":"msg_1","role":"assistant","model":"claude-opus-5","type":"message","provider":"firstParty","container":null,"context_management":null,"diagnostics":null,"input_transformations":[],"stop_reason":"tool_use","stop_sequence":null,"stop_details":null,"usage":{"input_tokens":5,"output_tokens":3,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_1h_input_tokens":0,"ephemeral_5m_input_tokens":0},"inference_geo":"","iterations":[{"input_tokens":2,"output_tokens":642,"cache_read_input_tokens":14984,"cache_creation_input_tokens":353,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":353},"type":"message","model":null}],"output_tokens_details":{"thinking_tokens":254},"server_tool_use":{"web_search_requests":0,"web_fetch_requests":0},"service_tier":"standard","speed":"standard"},"content":[{"type":"text","text":"Checking the repo.","citations":[]},{"type":"thinking","thinking":"Let me check.","signature":"sig-1"},{"type":"redacted_thinking","data":"opaque"},{"type":"tool_use","id":"tu_bash","name":"Bash","input":{"command":"ls","description":"List files","timeout":120000,"run_in_background":true},"caller":{"type":"direct"}},{"type":"tool_use","id":"tu_edit","name":"Edit","input":{"file_path":"/tmp/a.rs","old_string":"a","new_string":"b","replace_all":false},"caller":{"type":"direct"}},{"type":"tool_use","id":"tu_write","name":"Write","input":{"file_path":"/tmp/b.rs","content":"fn main() {}","_redacted":true},"caller":{"type":"direct"}},{"type":"tool_use","id":"tu_ask","name":"AskUserQuestion","input":{"questions":[{"question":"Which colour?","header":"Colour","multiSelect":false,"options":[{"label":"Red","description":"Warm"},{"label":"Blue","description":"Cool"}]}]},"caller":{"type":"direct"}},{"type":"tool_use","id":"tu_skill","name":"Skill","input":{"skill":"workflow-authoring","args":"minimal"},"caller":{"type":"direct"}},{"type":"tool_use","id":"tu_search","name":"ToolSearch","input":{"query":"select:BashOutput","max_results":3},"caller":{"type":"direct"}},{"type":"tool_use","id":"tu_plan","name":"ExitPlanMode","input":{"plan":"Add a TODO","planFilePath":"/tmp/plan.md"},"caller":{"type":"direct"}},{"type":"tool_use","id":"tu_agent","name":"mcp__forge__agents__spawn","input":{"label":"reviewer","charter":"You are terse.","subagent_type":"general-purpose","prompt":"Review","run_in_background":false},"caller":{"type":"direct"}},{"type":"tool_use","id":"toolu_01UCpUph7upKdPgdHR6evy3X","name":"Monitor","input":{"description":"watch","command":"sleep 1","timeout_ms":60000},"caller":{"type":"direct"}},{"type":"tool_use","id":"tu_tell","name":"mcp__forge__agents__send_message","input":{"org":"TestOrg","project":"forge","label":"beta","message":"hello","name":"beta"},"caller":{"type":"direct"}},{"type":"tool_use","id":"tu_workflow","name":"Workflow","input":{"script":"export const meta = {};","name":"ping-pong"},"caller":{"type":"direct"}}]},"session_id":"s","parent_tool_use_id":null,"uuid":"u22","timestamp":"2026-12-21T00:00:00.000Z","request_id":"req_1","apiBlockIndex":0,"effort":"high","perTurnEffort":null,"user_message_uuid":"p1","user_message_uuids":["p1"],"tool_use_meta":[{"id":"tu1","display_name":"Bash","server_display_name":"bash"}],"wire_tool_inputs":{"toolu_01UCpUph7upKdPgdHR6evy3X":{"command":"sleep 1","description":"watch","timeout_ms":60000}},"subagent_type":"general-purpose","task_description":"do the task"}"#,
    // Extended result with model usage, permission denials, sub-agent stats
    // and every timing and accounting extra.
    r#"{"type":"result","subtype":"success","session_id":"s","is_error":false,"num_turns":3,"duration_ms":1000,"duration_api_ms":800,"stop_reason":"end_turn","total_cost_usd":0.0876625,"usage":{"input_tokens":6,"output_tokens":1016,"cache_creation_input_tokens":4173,"cache_read_input_tokens":41005,"cache_creation":{"ephemeral_1h_input_tokens":4173,"ephemeral_5m_input_tokens":0},"inference_geo":"not_available","iterations":[{"input_tokens":2,"output_tokens":642,"cache_read_input_tokens":14984,"cache_creation_input_tokens":353,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":353},"type":"message","model":null}],"output_tokens_details":{"thinking_tokens":254},"server_tool_use":{"web_search_requests":0,"web_fetch_requests":0},"service_tier":"standard","speed":"standard"},"result":"Done.","structured_output":{"answer":42},"modelUsage":{"claude-opus-5[1m]":{"inputTokens":6,"outputTokens":1016,"cacheReadInputTokens":41005,"cacheCreationInputTokens":4173,"webSearchRequests":0,"costUSD":0.0876625,"contextWindow":1000000,"maxOutputTokens":64000,"thinkingTokens":254,"canonicalModel":"claude-opus-5","provider":"firstParty","costBasis":"list"}},"permission_denials":[{"tool_name":"Read","tool_use_id":"tu_r","tool_input":{"file_path":"/tmp/a.txt"}},{"tool_name":"Bash","tool_use_id":"tu_b","tool_input":{"command":"ls","description":"List"}},{"tool_name":"ExitPlanMode","tool_use_id":"tu_p","tool_input":{"plan":"Add a TODO","planFilePath":"/tmp/plan.md"}},{"tool_name":"Write","tool_use_id":"tu_w","tool_input":{"content":"x"}}],"errors":[],"uuid":"u23","terminal_reason":"completed","fast_mode_state":"off","fast_mode_disabled_reason":"sdk_opt_in_required","subagent_stats":{"spawned":0,"requested":{"background":0,"foreground":0,"unset":0},"started_in_background":0,"max_depth":0,"spawned_by_subagents":0,"completed":0,"failed":0,"killed":{"parent":0,"user":0,"system":0},"refused":{"depth_limit":0,"concurrency_limit":0,"budget":0},"by_type":{}},"api_error_status":null,"result_index":0,"queued_turn_count":0,"origin":{"kind":"task-notification"},"local_command":"compact","request_sent_wall_ms":1793247290617,"first_content_frame_ms":1585,"time_to_request_ms":21,"ttft_ms":2991,"ttft_stream_ms":1584,"user_message_uuid":"p1","user_message_uuids":["p1"]}"#,
    // Rich user turn with image content and the union of tool-use result
    // shapes across file, git, question, stats and usage payloads.
    r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":[{"type":"text","text":"ok","tool_name":"Bash"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"},"tool_name":"Read"}],"is_error":false},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}},{"type":"text","text":"hello"}]},"session_id":"s","parent_tool_use_id":null,"uuid":"p2","timestamp":"2026-12-21T00:00:00.000Z","tool_result_meta":[{"id":"tu1","non_execution_kind":"permission-rule"}],"subagent_type":"general-purpose","task_description":"do the task","tool_use_result":{"status":"completed","prompt":"Run echo","agentId":"a1","agentType":"general-purpose","harnessNoteCount":0,"harnessTailCount":0,"harnessSectionHash":"966a","content":[{"type":"text","text":"ok"}],"resolvedModel":"claude-opus-5[1m]","totalDurationMs":3160,"totalTokens":11010,"totalToolUseCount":1,"usage":{"input_tokens":2,"cache_creation_input_tokens":683,"cache_read_input_tokens":10294,"output_tokens":31,"output_tokens_details":{"thinking_tokens":0},"server_tool_use":{"web_search_requests":0,"web_fetch_requests":0},"service_tier":"standard","cache_creation":{"ephemeral_1h_input_tokens":0,"ephemeral_5m_input_tokens":683},"inference_geo":"not_available","iterations":[{"input_tokens":2,"output_tokens":31,"cache_read_input_tokens":10294,"cache_creation_input_tokens":683,"cache_creation":{"ephemeral_5m_input_tokens":683,"ephemeral_1h_input_tokens":0},"type":"message","model":null}],"speed":"standard"},"toolStats":{"readCount":0,"searchCount":0,"bashCount":1,"editFileCount":0,"linesAdded":0,"linesRemoved":0,"otherToolCount":0},"stdout":"ok","stderr":"","interrupted":false,"isImage":false,"noOutputExpected":false,"backgroundTaskId":"bm16n672t","isAsync":false,"description":"Run echo","outputFile":"/tmp/out.txt","canReadOutputFile":true,"filePath":"/tmp/a.txt","matches":[],"originalFile":null,"structuredPatch":[],"success":true,"userModified":false,"commandName":"workflow-authoring","query":"select:BashOutput","persistent":false,"timeoutMs":60000,"total_deferred_tools":11,"type":"text","file":{"base64":"AAAA","content":"line\n","type":"image/png","filePath":"/tmp/a.txt","numLines":4,"originalSize":68,"startLine":1,"totalLines":4,"dimensions":{"originalWidth":1,"originalHeight":1,"displayWidth":1,"displayHeight":1}},"gitOperation":{"branch":{"action":"rebased","ref":"main"},"commit":{"branch":"topic2","kind":"committed","sha":"41ede84"},"pr":{"action":"created","number":123,"url":"https://github.com/example/example/pull/123"},"push":{"branch":"main"}},"questions":[{"question":"Which colour do you prefer?","header":"Colour","multiSelect":false,"options":[{"label":"Red","description":"Warm"},{"label":"Blue","description":"Cool"}]}],"answers":{"Which colour do you prefer?":""},"annotations":{"Which colour do you prefer?":{"notes":"test feedback"}},"summary":"done","runId":"wf_1","scriptPath":"/tmp/wf.js","taskId":"t1","taskType":"local_workflow","transcriptDir":"/tmp/tr","workflowName":"ping-pong"}}"#,
    // Array-form tool-use result with the replay and synthetic markers.
    r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"ok"}]},"session_id":"s","parent_tool_use_id":null,"uuid":"p3","timestamp":"2026-12-21T00:00:00.000Z","isReplay":false,"isSynthetic":true,"tool_use_result":[{"type":"text","text":"ok"}]}"#,
    // Turn-duration summary and the CLI's fatal error frame: the two
    // remaining documented wire variants. `uuid` is required on
    // `turn_duration`; without it the untagged system repr falls back to the
    // generic shape instead of `Message::TurnDuration`.
    r#"{"type":"system","subtype":"turn_duration","session_id":"s","uuid":"u24","durationMs":42,"messageCount":3}"#,
    r#"{"type":"error","error":"boom","session_id":"s"}"#,
];

/// One decoded wire message, for the sample that stands for the chat
/// payload. Taken from [`CHAT_SAMPLES`] so the pinned shape is fixed here
/// with the rest of the socket contract; the hook lifecycle frame is
/// first, so the hook keys the chat fold reads stay in the record.
fn sample_message() -> Message {
    match decode_dispatch(CHAT_SAMPLES[0], 1) {
        DecodedLine::Message(message) => *message,
        other => panic!("CHAT_SAMPLES[0] must decode to a Message, got {other:?}"),
    }
}

struct Contract {
    records: Vec<(&'static str, String)>,
    frames: Vec<(&'static str, usize)>,
    update_payload_sampled: Vec<String>,
    payload_frames_sampled: Vec<String>,
    chat_keys: usize,
    chat_paths: usize,
    chat_nulls: usize,
    chat_empty_arrays: usize,
}

fn seat() -> SessionSlot {
    SessionSlot::orchestrator("TestOrg", "proj")
}

/// The frame census, plus the one update payload this record samples.
///
/// The samples are what prove the derived wire names: every `ServerMessage`
/// and every `Subject` is built, encoded, and compared against the name the
/// census derives, so a change to either container's `rename_all` is caught
/// rather than trusted.
fn frames_record() -> Value {
    let seat = seat();

    assert_no_split_renames();

    // Every name this record carries, against the names serde accepts. The
    // samples below check the same thing for twelve variants by encoding a
    // value; this checks all of them, which is the part a `rename` could
    // otherwise move while the record stayed green.
    assert_serde_names!(r#"{"kind":"__forge_probe__"}"#, ServerMessage, SERVER_MESSAGE_VARIANTS);
    assert_serde_names!(r#"{"kind":"__forge_probe__"}"#, ClientMessage, CLIENT_MESSAGE_VARIANTS);
    assert_serde_names!(r#""__forge_probe__""#, Subject, SUBJECT_VARIANTS);
    assert_serde_names!(r#""__forge_probe__""#, SessionUpdate, SESSION_UPDATE_VARIANTS);
    assert_serde_names!(r#""__forge_probe__""#, Command, COMMAND_VARIANTS);
    assert_serde_names!(
        r#"{"state":"__forge_probe__"}"#,
        ThreadResolutionWire,
        THREAD_RESOLUTION_VARIANTS
    );
    assert_serde_names!(r#""__forge_probe__""#, OutdatedReasonWire, OUTDATED_REASON_VARIANTS);
    assert_serde_names!(
        r#""__forge_probe__""#,
        DocumentHandOffEnding,
        DOCUMENT_HAND_OFF_ENDING_VARIANTS
    );
    assert_eq!(document_hand_off_ending_census(&DocumentHandOffEnding::NotNow), "NotNow",);
    // The census functions are the compiler-checked half: a variant added or
    // removed from either enum fails here before the record can state it.
    assert_eq!(
        thread_resolution_census(&ThreadResolutionWire::Placed { line: 1, moved_from: None }),
        "Placed",
    );
    assert_eq!(outdated_reason_census(&OutdatedReasonWire::Gone), "Gone");

    let samples = [
        ServerMessage::Settings {
            document: forge_primitives::SettingsDocument {
                fingerprint: "0123456789abcdef".to_owned(),
                areas: vec![forge_primitives::SettingsArea {
                    id: "server".to_owned(),
                    keys: vec![forge_primitives::SettingsKey {
                        path: "server.port".to_owned(),
                        leaf: "port".to_owned(),
                        group: vec!["server".to_owned()],
                        pattern: "server.port".to_owned(),
                        kind: forge_primitives::SettingKind::Number,
                        value: serde_json::json!(8790),
                        class: forge_primitives::EffectClass::Restart,
                        edit: forge_primitives::SettingsEdit {
                            kind: forge_primitives::EditKind::Number,
                            allowed: vec!["8790".to_owned(), "8791".to_owned()],
                            required: true,
                            group: Some("server".to_owned()),
                        },
                    }],
                }],
            },
        },
        ServerMessage::Greeting {
            version: PROTOCOL_VERSION,
            forge_version: forge_server::FORGE_VERSION.to_owned(),
            forge_version_short: forge_server::FORGE_VERSION_SHORT.to_owned(),
            settings: ClientSettings {
                mark: None,
                theme: None,
                font: None,
                dictate: forge_workspace::DictateAxes::default(),
            },
        },
        ServerMessage::Snapshot {
            subject: Subject::Home,
            version: StreamVersion(1),
            data: Value::Null,
            ask: Some(1),
            push: None,
        },
        ServerMessage::Update {
            update: Box::new(SessionUpdate::CatalogLoaded),
            seq: None,
            span: 0,
        },
        ServerMessage::Page { conversation: seat.clone(), turns: Vec::new(), cursor: None },
        ServerMessage::SettledTurns {
            slot: seat.clone(),
            turns: Vec::new(),
            seq: 0,
            reread: false,
        },
        ServerMessage::Reply { reply_to: 1, body: Value::Null },
        ServerMessage::Error {
            what: "what".to_owned(),
            why: "why".to_owned(),
            // Named, which is the shape a `more` refusal carries: the field is
            // what lets a client holding several seats' asks drain only its
            // own.
            seat: Some(seat.clone()),
            dispatch_id: Some(1),
            ask: None,
            epoch: None,
        },
        ServerMessage::BrowserView {
            id: 1,
            profile: "shared".to_owned(),
            tab: 2,
            controller: Some(9),
            viewers: 2,
            viewer: 9,
            editable: true,
        },
        ServerMessage::BrowserNavState { id: 1, tab: 2, can_back: true, can_forward: false },
        ServerMessage::BrowserSurfaceFailed {
            id: 1,
            tab: 2,
            reason: "the browser host exited".to_owned(),
        },
        ServerMessage::BrowserTabs {
            id: 1,
            profile: "TestOrg/default".to_owned(),
            up: true,
            connected: true,
            closing_at_ms: None,
            rows: Vec::new(),
        },
        ServerMessage::DocumentRead {
            session: seat.clone(),
            path: "/proj/docs/readme.md".to_owned(),
            document_kind: forge_primitives::document::DocumentKind::Markdown,
            bytes: "IyBoaQo=".to_owned(),
            reviewable: true,
            content_hash: "7".to_owned(),
            threads: Vec::new(),
            reviews: Vec::new(),
        },
        ServerMessage::DispatchPage {
            conversation: seat.clone(),
            dispatch: "toolu_dispatch".to_owned(),
            messages: vec![json!({
                "type": "assistant",
                "uuid": "d1",
                "session_id": "s",
                "parent_tool_use_id": "toolu_dispatch",
                "message": {
                    "id": "m-d1",
                    "role": "assistant",
                    "model": "claude-opus-5",
                    "content": [{"type": "text", "text": "child"}],
                },
            })],
            cursor: Some("u:d1".to_owned()),
            state: DispatchPageState::Frames,
        },
        ServerMessage::DispatchFrame {
            conversation: seat.clone(),
            dispatch: "toolu_dispatch".to_owned(),
            msg: Box::new(sample_message()),
        },
    ];

    for sample in &samples {
        let encoded = serde_json::to_value(sample).expect("a captured frame encodes");
        let tag = encoded
            .get("kind")
            .and_then(Value::as_str)
            .expect("every server message is tagged on `kind`");
        assert_eq!(
            tag,
            wire_name(server_message_census(sample)),
            "the derived wire name is not the one the server writes"
        );
    }

    let subjects = [
        Subject::Home,
        Subject::Board { org: "TestOrg".to_owned(), name: "proj".to_owned() },
        Subject::Archived,
        Subject::Usage,
        Subject::Session(seat.clone()),
        Subject::DictateModels,
        Subject::Dictate,
    ];
    for subject in &subjects {
        let encoded = serde_json::to_value(subject).expect("a subject encodes");
        assert_eq!(
            external_tag(&encoded),
            wire_name(subject_census(subject)),
            "a subject's wire name moved"
        );
    }

    let command = Command::Cancel { key: seat.clone() };
    let encoded = serde_json::to_value(&command).expect("a command encodes");
    assert_eq!(
        external_tag(&encoded),
        wire_name(command_census(&command)),
        "a command's wire name moved"
    );

    // **Every variant**, because they are cheap and the client writes these
    // tags by hand: nothing else in the tree would notice one moving.
    let client_messages = [
        ClientMessage::Subscribe { what: Subject::Home, answering: false, review: false, ask: 1 },
        ClientMessage::Unsubscribe { what: Subject::Home },
        ClientMessage::Showing { seat: None },
        ClientMessage::Showing { seat: Some(seat.clone()) },
        ClientMessage::Command {
            command: Box::new(Command::Cancel { key: seat.clone() }),
            reply_to: None,
        },
        ClientMessage::More { conversation: seat.clone(), before: None, turns: 1 },
        ClientMessage::SeatRange { slot: seat.clone(), epoch: None, from: 1, to: 2, ask: 2 },
        ClientMessage::CommitDiff { session: seat.clone(), sha: "4f68708".to_owned() },
        ClientMessage::BrowserView { seat: seat.clone(), tab: Some(3), reply_to: None },
        ClientMessage::BrowserFileAnswer { id: 1, files: Vec::new() },
        ClientMessage::BrowserDetach,
        ClientMessage::BrowserInput {
            seq: 1,
            event: forge_primitives::browser::BrowserInputEvent::Text { text: "hi".to_owned() },
        },
        ClientMessage::BrowserControl { take: true },
        ClientMessage::BrowserNav { back: true },
        ClientMessage::BrowserResize { width: 1280, height: 800, scale: 2.0 },
        ClientMessage::BrowserTabs { seat: seat.clone(), reply_to: None },
        ClientMessage::DocumentRead {
            session: seat.clone(),
            path: "docs/readme.md".to_owned(),
            reviewable: true,
        },
        ClientMessage::FileContent {
            session: seat.clone(),
            path: "src/lib.rs".to_owned(),
            sha: None,
        },
        ClientMessage::ClientPerf {
            records: vec![json!({
                "schema": "forge-perf/v1",
                "kind": "frame",
                "run_id": "r",
                "ts_ms": 3,
            })],
        },
        ClientMessage::CallOutputWatch {
            session: seat.clone(),
            call_id: "toolu_1".to_owned(),
            watch: true,
        },
        ClientMessage::Dispatch {
            conversation: seat.clone(),
            dispatch: "toolu_dispatch".to_owned(),
            before: Some("u:d1".to_owned()),
            turns: 20,
        },
        ClientMessage::WatchDispatch {
            conversation: seat.clone(),
            dispatch: "toolu_dispatch".to_owned(),
            watch: true,
        },
    ];
    for sample in &client_messages {
        let encoded = serde_json::to_value(sample).expect("a client message encodes");
        let tag = encoded
            .get("kind")
            .and_then(Value::as_str)
            .expect("every client message is tagged on `kind`");
        assert_eq!(
            tag,
            wire_name(client_message_census(sample)),
            "a client message's wire name moved"
        );
    }

    // The payloads this record samples. `ChatAppended` is #1321's: the
    // Rust field is `actions` and the wire name is `hookCount`, and a fold
    // reading the Rust one draws nothing. `Page` is what the client pages on,
    // and an empty page pins nothing about a turn.
    // The sample carries a real sender, not `None`: the field is part of the
    // `chat_appended` payload a client arms its follow off, so the record has
    // to show it on the frame shape it walks.
    let update_sample = SessionUpdate::ChatAppended {
        key: seat.clone(),
        msg: sample_message(),
        source: Some(forge_workspace::PromptSource::You),
    };
    let encoded = serde_json::to_value(&update_sample).expect("the update sample encodes");
    assert_eq!(
        external_tag(&encoded),
        wire_name(session_update_census(&update_sample)),
        "an update's wire name moved"
    );

    let mut payload_sampled: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    payload_sampled.insert("ChatAppended".to_owned(), shape_of(&an_update(update_sample)));
    // **The refusal's own id** (#1583): the page reads `dispatch_id` by hand
    // to mark the press a refusal names, so a rename would leave every refusal
    // unattributed with both sides' suites green. The ask/epoch echo a
    // subscribe or seat_range refusal carries rides beside it (v51).
    payload_sampled.insert(
        "Error".to_owned(),
        shape_of(&ServerMessage::Error {
            what: "seat_range".to_owned(),
            why: "the seat's occupant has changed since those numbers were minted".to_owned(),
            seat: Some(seat.clone()),
            dispatch_id: Some(1),
            ask: Some(2),
            epoch: Some(forge_primitives::SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45")),
        }),
    );
    // **The settings document's own field names.** The client parses this
    // payload by hand with no compile link, so a rename of `document`,
    // `areas`, `keys`, `path`, `kind` or `value` would leave the shell's axes
    // unset while every census line stayed green; `class` and `edit` are
    // carried for the settings tools' readers.
    payload_sampled.insert(
        "Settings".to_owned(),
        shape_of(&ServerMessage::Settings {
            document: forge_primitives::SettingsDocument {
                fingerprint: "0123456789abcdef".to_owned(),
                areas: vec![forge_primitives::SettingsArea {
                    id: "server".to_owned(),
                    keys: vec![forge_primitives::SettingsKey {
                        path: "server.port".to_owned(),
                        leaf: "port".to_owned(),
                        group: vec!["server".to_owned()],
                        pattern: "server.port".to_owned(),
                        kind: forge_primitives::SettingKind::Number,
                        value: serde_json::json!(8790),
                        class: forge_primitives::EffectClass::Restart,
                        edit: forge_primitives::SettingsEdit {
                            kind: forge_primitives::EditKind::Number,
                            allowed: vec!["8790".to_owned(), "8791".to_owned()],
                            required: true,
                            group: Some("server".to_owned()),
                        },
                    }],
                }],
            },
        }),
    );
    // **The machine turn's own field path.** A rename of `machine` makes the
    // client's `machineTurn()` read null, the composer never stands down, and
    // every other test stays green. The VALUE (`handoff`) is held by
    // `wire.rs`'s mid-handoff record test, which is where a value is pinned.
    payload_sampled.insert(
        "MachineTurn".to_owned(),
        shape_of(&an_update(SessionUpdate::MachineTurn {
            key: seat.clone(),
            machine: Some(forge_primitives::runtime_view::MachineTurn::Handoff),
        })),
    );
    payload_sampled.insert(
        "Page".to_owned(),
        shape_of(&ServerMessage::Page {
            conversation: seat.clone(),
            turns: vec![TurnWire {
                key: Some("turn-1".to_owned()),
                // **A fired prompt's row, block and all**: the cron schedule
                // rides the row itself, so a rename of its keys must move the
                // record rather than leave every gate green.
                messages: vec![json!({
                    "type": "user",
                    "uuid": "p-cron",
                    "cron": {"cron_id": "c1", "description": "Morning summary"},
                    "message": {
                        "role": "user",
                        "content": [{ "type": "text", "text": "summarise overnight CI" }],
                    },
                })],
            }],
            cursor: Some("message-1".to_owned()),
        }),
    );
    // **The delta a turn end pushes**, whose fields a client reads by hand:
    // the slot it belongs to, the turns the server's fold settled, the
    // turn-end seq it follows and the explicit reread cue. A rename of any of
    // them would fail no census line while the settled delta stopped finding
    // its seat, its rows or its re-read fallback.
    payload_sampled.insert(
        "SettledTurns".to_owned(),
        shape_of(&ServerMessage::SettledTurns {
            slot: seat.clone(),
            turns: Vec::new(),
            seq: 0,
            reread: false,
        }),
    );
    // **The vault's own frames.** The client reads `refresh_token` by hand to
    // rewrite its sealed blob, `locked` to drop the material, and the
    // enrolment list's ids to detect a revocation; a rename would fail no
    // census line and silently stop any of the three.
    payload_sampled.insert(
        "VaultRotated".to_owned(),
        shape_of(&an_update(SessionUpdate::VaultRotated {
            refresh_token: "sample-refresh-token".to_owned(),
        })),
    );
    payload_sampled.insert(
        "VaultLockChanged".to_owned(),
        shape_of(&an_update(SessionUpdate::VaultLockChanged { locked: true })),
    );
    payload_sampled.insert(
        "BiometricEnrolmentsChanged".to_owned(),
        shape_of(&an_update(SessionUpdate::BiometricEnrolmentsChanged {
            enrolments: vec![forge_primitives::biometric::BiometricEnrolment {
                id: uuid::Uuid::new_v4(),
                device: "this device".to_owned(),
                created_at: std::time::SystemTime::UNIX_EPOCH,
                purposes: vec![forge_primitives::biometric::BiometricPurpose {
                    purpose: "vault".to_owned(),
                    created_at: std::time::SystemTime::UNIX_EPOCH,
                    // Sampled as a set stamp: it rides the list, and a rename
                    // here would make every row read as never used.
                    last_used_at: Some(
                        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(60),
                    ),
                }],
            }],
        })),
    );
    // **The repair's answer, where the numbers ARE the contract.** A client
    // resumes its own sequence from the last `seq` it is handed, and a rename
    // inside this payload - a frame's number, or the update it carries - would
    // fail no census line while the client read undefined and kept asking for
    // a stretch that can never arrive.
    payload_sampled.insert(
        "SeatFrames".to_owned(),
        shape_of(&ServerMessage::SeatFrames {
            slot: seat.clone(),
            epoch: Some(forge_primitives::SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45")),
            frames: vec![forge_server::transport::envelope::SeatFrameWire {
                seq: 7,
                update: forge_server::surface::SessionUpdate::TurnComplete {
                    key: seat.clone(),
                    terminal_reason: None,
                },
            }],
            ask: 7,
        }),
    );
    // The greeting, because its settings gained the dictate axes a
    // capturing client starts on - and its own fields the release identity a
    // skew names the other half by: without a sample, either is as invisible
    // to this record as it was before the record existed.
    payload_sampled.insert(
        "Greeting".to_owned(),
        shape_of(&ServerMessage::Greeting {
            version: PROTOCOL_VERSION,
            forge_version: forge_server::FORGE_VERSION.to_owned(),
            forge_version_short: forge_server::FORGE_VERSION_SHORT.to_owned(),
            settings: ClientSettings {
                mark: None,
                theme: None,
                font: None,
                dictate: forge_workspace::DictateAxes::default(),
            },
        }),
    );
    // The viewer's state frame, whose fields a client reads by name: the
    // profile id the binary frames carry, the key it draws, who holds the
    // controller role and how many are attached. A rename would move no
    // census line, and the strip would read undefined for ever.
    payload_sampled.insert(
        "BrowserView".to_owned(),
        shape_of(&ServerMessage::BrowserView {
            id: 1,
            profile: "shared".to_owned(),
            tab: 2,
            controller: Some(9),
            viewers: 2,
            viewer: 9,
            editable: true,
        }),
    );
    // The history frame the bar's arrows read.
    payload_sampled.insert(
        "BrowserNavState".to_owned(),
        shape_of(&ServerMessage::BrowserNavState {
            id: 1,
            tab: 2,
            can_back: true,
            can_forward: false,
        }),
    );
    // **The failure the surface draws**: the id and tab pick which page
    // stopped, and the reason is the sentence under it. A rename here fails
    // nothing in the census while a dead browser leaves no words.
    payload_sampled.insert(
        "BrowserSurfaceFailed".to_owned(),
        shape_of(&ServerMessage::BrowserSurfaceFailed {
            id: 1,
            tab: 2,
            reason: "the browser host exited (pid 42); the next call brings it back".to_owned(),
        }),
    );
    // **A hand-off's answer, where the door and the connection ARE the
    // provenance.** The resolved update used to carry a bare `ending`; the
    // ending, the door that sent it and the connection that carried it now
    // cross together, and a rename inside this payload would leave a dock
    // saying nothing about the hand that answered it. `ChatAppended` and
    // `SeatFrames` sample the update's own frame; this is the payload a
    // resolved hand-off is read from.
    payload_sampled.insert(
        "BrowserHandOffResolved".to_owned(),
        shape_of(&ServerMessage::Update {
            update: Box::new(forge_server::surface::SessionUpdate::BrowserHandOffResolved {
                key: seat.clone(),
                id: uuid::Uuid::from_u128(7),
                answer: forge_primitives::browser::HandOffAnswer {
                    ending: forge_primitives::browser::HandOffEnding::Feedback,
                    source: forge_primitives::browser::HandOffSource::Feedback,
                    client: Some(3),
                },
            }),
            seq: Some(9),
            span: 0,
        }),
    );
    // **A held vault call's own shape.** The dock draws the tool, item,
    // field, masked diff and attachment from names it writes by hand; a
    // rename here fails no census line while the card draws an empty ask.
    let mut vault_draft = forge_primitives::vault::VaultDraft::new(
        forge_primitives::vault::VaultTool::Get,
        "read 'bank'",
    );
    vault_draft.item_id = Some("cipher-id".to_owned());
    vault_draft.item_name = Some("bank".to_owned());
    vault_draft.field = Some("password".to_owned());
    vault_draft.destination = Some("/tmp/forge-vault-sample/password".to_owned());
    vault_draft.masked_diff = Some("password changed".to_owned());
    vault_draft.attachment = Some(forge_primitives::vault::VaultAttachmentDraft {
        name: "notes.txt".to_owned(),
        size: 97,
        replaces: None,
    });
    vault_draft.needs_unlock = true;
    payload_sampled.insert(
        "VaultAskPending".to_owned(),
        shape_of(&ServerMessage::Update {
            update: Box::new(forge_server::surface::SessionUpdate::VaultAskPending {
                key: seat.clone(),
                draft: vault_draft,
            }),
            seq: Some(9),
            span: 0,
        }),
    );
    // **A held vault batch's own shape.** The dock reads `id`, `summary`,
    // `actions` and `needs_unlock`, and each action's `tool`, `summary`,
    // `item_id`, `item_name`, `field`, `destination`, `masked_diff` and
    // `attachment`; a rename here fails no census line while the batch card
    // draws empty rows.
    let batch_draft = forge_primitives::vault::VaultBatchDraft::new(vec![
        forge_primitives::vault::VaultBatchItem {
            tool: forge_primitives::vault::VaultTool::Update,
            summary: "change password on 'bank'".to_owned(),
            item_id: Some("cipher-id".to_owned()),
            item_name: Some("bank".to_owned()),
            field: Some("password".to_owned()),
            destination: None,
            masked_diff: Some("password changed".to_owned()),
            attachment: Some(forge_primitives::vault::VaultAttachmentDraft {
                name: "notes.txt".to_owned(),
                size: 97,
                replaces: Some("old-attachment".to_owned()),
            }),
        },
        forge_primitives::vault::VaultBatchItem {
            tool: forge_primitives::vault::VaultTool::Get,
            summary: "read the password for 'bank'".to_owned(),
            item_id: Some("cipher-id".to_owned()),
            item_name: Some("bank".to_owned()),
            field: Some("password".to_owned()),
            destination: Some("/tmp/forge-vault-sample/a-1/password".to_owned()),
            masked_diff: None,
            attachment: None,
        },
    ])
    .with_unlock_state(true);
    payload_sampled.insert(
        "VaultBatchAskPending".to_owned(),
        shape_of(&ServerMessage::Update {
            update: Box::new(forge_server::surface::SessionUpdate::VaultBatchAskPending {
                key: seat.clone(),
                draft: batch_draft,
            }),
            seq: Some(9),
            span: 0,
        }),
    );
    payload_sampled.insert(
        "VaultAskResolved".to_owned(),
        shape_of(&ServerMessage::Update {
            update: Box::new(forge_server::surface::SessionUpdate::VaultAskResolved {
                key: seat.clone(),
                id: uuid::Uuid::from_u128(12),
                ending: forge_primitives::vault::VaultAskEnding::Approved,
            }),
            seq: Some(9),
            span: 0,
        }),
    );
    // **A held config write's own shape.** The dock draws every key in the
    // save and both of its values, and a rename inside this payload fails no
    // census line while the write draws an empty card nobody can approve
    // knowingly.
    payload_sampled.insert(
        "SettingsWritePending".to_owned(),
        shape_of(&ServerMessage::Update {
            update: Box::new(forge_server::surface::SessionUpdate::SettingsWritePending {
                key: seat.clone(),
                ask: forge_primitives::settings::SettingsWriteAsk {
                    id: uuid::Uuid::from_u128(11),
                    edits: vec![
                        forge_primitives::settings::SettingsWriteChange {
                            key: "orgs.Default.projects.forge.max_threads".to_owned(),
                            current: serde_json::json!(2),
                            proposed: serde_json::json!(4),
                            unset: false,
                            removed: false,
                        },
                        forge_primitives::settings::SettingsWriteChange {
                            key: "accounts.Qwen4".to_owned(),
                            current: serde_json::json!({
                                "display_name": "Qwen4",
                                "provider": "anthropic",
                                "base_url": "http://127.0.0.1:4010",
                                "token": "<masked>",
                                "models": ["qwen4-35b-a3b"],
                            }),
                            proposed: serde_json::Value::Null,
                            unset: true,
                            removed: true,
                        },
                    ],
                },
            }),
            seq: Some(9),
            span: 0,
        }),
    );
    // **The strip's whole read**: the host's health, the idle deadline and
    // the rows, with each row's owner and state. A rename inside the list
    // fails no census line while the strip draws an unowned, unstated tab.
    payload_sampled.insert(
        "BrowserTabs".to_owned(),
        shape_of(&ServerMessage::BrowserTabs {
            id: 1,
            profile: "TestOrg/default".to_owned(),
            up: true,
            connected: true,
            closing_at_ms: Some(1_760_000_000_000),
            rows: vec![forge_primitives::browser::BrowserTabRow {
                number: 2,
                title: "portal".to_owned(),
                url: "https://x/".to_owned(),
                owner: seat.clone(),
                person: false,
                opener: None,
                state: forge_primitives::browser::BrowserTabState::InUse,
                dialog: None,
            }],
        }),
    );
    // **The document read's answer, where a rename would leave the viewer
    // rendering nothing.** `document_kind` is what a route branches on to
    // pick its renderer and `bytes` is what it draws, and neither is a name
    // the census sees - a rename inside this payload would fail nothing
    // while the page drew a blank document. The seat crosses back because a
    // client holding several seats routes each answer to its own viewer.
    // One thread and one set ride the sample: the document's own review
    // crosses INSIDE this answer, and an empty list would pin nothing about
    // the shapes the viewer parses its comments out of.
    payload_sampled.insert(
        "DocumentRead".to_owned(),
        shape_of(&ServerMessage::DocumentRead {
            session: seat.clone(),
            path: "/proj/docs/readme.md".to_owned(),
            document_kind: forge_primitives::document::DocumentKind::Markdown,
            bytes: "IyBoaQo=".to_owned(),
            reviewable: true,
            content_hash: "7".to_owned(),
            threads: vec![
                // One PLACED thread, moved, so `line` and `moved_from` are
                // in the record: a rename of either draws every thread at 0.
                ReviewedThreadWire {
                    thread: forge_primitives::review::ReviewThread {
                        id: "d1".to_owned(),
                        anchor: forge_primitives::review::ReviewAnchor {
                            path: "/proj/docs/readme.md".to_owned(),
                            side: forge_primitives::review::ReviewSide::New,
                            line: 3,
                            content_hash: 7,
                            context: vec!["^ # hi".to_owned()],
                            base_ref: forge_primitives::review::doc_scope_ref(
                                "/proj/docs/readme.md",
                            ),
                            html: None,
                        },
                        comments: vec![forge_primitives::review::ReviewComment {
                            author: forge_primitives::review::ReviewAuthor::User,
                            text: "one line, please".to_owned(),
                            at: "2026-10-12T00:00:00Z".to_owned(),
                            review_id: Some("r1".to_owned()),
                        }],
                        status: forge_primitives::review::ReviewStatus::Open,
                        created_at: "2026-10-12T00:00:00Z".to_owned(),
                        updated_at: "2026-10-12T00:00:00Z".to_owned(),
                        commit: None,
                    },
                    resolution: Some(ThreadResolutionWire::Placed { line: 4, moved_from: Some(3) }),
                    excerpt: Some(vec!["^ # hi".to_owned()]),
                },
                // And one OUTDATED thread, so the reason's own shapes ride too.
                ReviewedThreadWire {
                    thread: forge_primitives::review::ReviewThread {
                        id: "d2".to_owned(),
                        anchor: forge_primitives::review::ReviewAnchor {
                            path: "/proj/docs/readme.md".to_owned(),
                            side: forge_primitives::review::ReviewSide::New,
                            line: 7,
                            content_hash: 8,
                            context: vec!["^ old".to_owned()],
                            base_ref: forge_primitives::review::doc_scope_ref(
                                "/proj/docs/readme.md",
                            ),
                            html: None,
                        },
                        comments: Vec::new(),
                        status: forge_primitives::review::ReviewStatus::Open,
                        created_at: "2026-10-12T00:00:00Z".to_owned(),
                        updated_at: "2026-10-12T00:00:00Z".to_owned(),
                        commit: None,
                    },
                    resolution: Some(ThreadResolutionWire::Outdated {
                        reason: OutdatedReasonWire::Gone,
                    }),
                    excerpt: None,
                },
                // The AMBIGUOUS reason's own `matches`: the client reads it
                // with a silent `?? 0`, so a rename would draw zero matches
                // everywhere and nothing would say so.
                ReviewedThreadWire {
                    thread: forge_primitives::review::ReviewThread {
                        id: "d3".to_owned(),
                        anchor: forge_primitives::review::ReviewAnchor {
                            path: "/proj/docs/readme.md".to_owned(),
                            side: forge_primitives::review::ReviewSide::New,
                            line: 9,
                            content_hash: 9,
                            context: vec!["^ twice".to_owned()],
                            base_ref: forge_primitives::review::doc_scope_ref(
                                "/proj/docs/readme.md",
                            ),
                            html: None,
                        },
                        comments: Vec::new(),
                        status: forge_primitives::review::ReviewStatus::Open,
                        created_at: "2026-10-12T00:00:00Z".to_owned(),
                        updated_at: "2026-10-12T00:00:00Z".to_owned(),
                        commit: None,
                    },
                    resolution: Some(ThreadResolutionWire::Outdated {
                        reason: OutdatedReasonWire::Ambiguous { matches: 2 },
                    }),
                    excerpt: None,
                },
            ],
            reviews: vec![forge_primitives::ReviewSet {
                id: "r1".to_owned(),
                number: 1,
                summary: None,
                created_at: "2026-10-12T00:00:00Z".to_owned(),
            }],
        }),
    );
    // **The HTML and SVG document answers, and an element-anchored thread.**
    // v61 widened `document_kind` to `html` and `svg` and added the optional
    // `html` anchor to a thread for a rendered element; both sample answers
    // pin the kind's shape here, and the Html sample's thread carries the
    // `anchor.html` fields a viewer reads to re-attach a comment.
    payload_sampled.insert(
        "DocumentReadHtml".to_owned(),
        shape_of(&ServerMessage::DocumentRead {
            session: seat.clone(),
            path: "/proj/docs/page.html".to_owned(),
            document_kind: forge_primitives::document::DocumentKind::Html,
            bytes: "PHA+aGk8L3A+".to_owned(),
            reviewable: true,
            content_hash: "10".to_owned(),
            threads: vec![ReviewedThreadWire {
                thread: forge_primitives::review::ReviewThread {
                    id: "h1".to_owned(),
                    anchor: forge_primitives::review::ReviewAnchor {
                        path: "/proj/docs/page.html".to_owned(),
                        side: forge_primitives::review::ReviewSide::New,
                        line: 1,
                        content_hash: 10,
                        context: Vec::new(),
                        base_ref: forge_primitives::review::doc_scope_ref("/proj/docs/page.html"),
                        html: Some(forge_primitives::review::HtmlAnchor {
                            key: Some("pricing".to_owned()),
                            quote: "Per seat".to_owned(),
                            prefix: String::new(),
                            suffix: String::new(),
                            occurrence: 1,
                            label: "Pricing · p".to_owned(),
                            path: "article > p:nth-of-type(2)".to_owned(),
                        }),
                    },
                    comments: Vec::new(),
                    status: forge_primitives::review::ReviewStatus::Open,
                    created_at: "2026-10-12T00:00:00Z".to_owned(),
                    updated_at: "2026-10-12T00:00:00Z".to_owned(),
                    commit: None,
                },
                resolution: None,
                excerpt: None,
            }],
            reviews: Vec::new(),
        }),
    );
    payload_sampled.insert(
        "DocumentReadSvg".to_owned(),
        shape_of(&ServerMessage::DocumentRead {
            session: seat.clone(),
            path: "/proj/docs/chart.svg".to_owned(),
            document_kind: forge_primitives::document::DocumentKind::Svg,
            bytes: "PHN2Zy8+".to_owned(),
            reviewable: true,
            content_hash: "11".to_owned(),
            threads: Vec::new(),
            reviews: Vec::new(),
        }),
    );
    // The commit answer's own fields, one file with one hunk: the review
    // canvas parses these names (`diffLayerFrom` and the `diffFileFrom` it
    // maps with, in the client's `session/wire.ts`), and a rename among them
    // moves no census line - the scope would draw an empty table with
    // nothing failing.
    payload_sampled.insert(
        "CommitDiff".to_owned(),
        shape_of(&ServerMessage::CommitDiff {
            sha: "abc123".to_owned(),
            files: forge_primitives::git_diff::LayerState::Populated(vec![
                forge_workspace::env::git_diff::content::FileContent {
                    path: "src/a.rs".to_owned(),
                    old_path: None,
                    status: forge_primitives::git::FileStatus::Modified,
                    binary: false,
                    submodule: false,
                    truncated: false,
                    hunks: vec![forge_workspace::env::git_diff::hunks::Hunk {
                        old_start: 1,
                        old_count: 2,
                        new_start: 1,
                        new_count: 3,
                        lines: vec![
                            forge_workspace::env::git_diff::hunks::DiffLine {
                                kind: forge_workspace::env::git_diff::hunks::DiffLineKind::Context,
                                text: "one".to_owned(),
                                old_line: Some(1),
                                new_line: Some(1),
                            },
                            forge_workspace::env::git_diff::hunks::DiffLine {
                                kind: forge_workspace::env::git_diff::hunks::DiffLineKind::Added,
                                text: "two".to_owned(),
                                old_line: None,
                                new_line: Some(2),
                            },
                        ],
                    }],
                },
            ]),
            truncated: false,
        }),
    );
    // The file-content answer's own fields: the review page keys its reads
    // by the three names carried back here, and the lines it draws come out
    // of `lines`. A rename among them leaves a page waiting on an answer it
    // cannot route, with nothing failing.
    payload_sampled.insert(
        "FileContent".to_owned(),
        shape_of(&ServerMessage::FileContent {
            session: SessionSlot::orchestrator("TestOrg", "proj"),
            path: "src/a.rs".to_owned(),
            sha: Some("abc123".to_owned()),
            content: forge_server::transport::wire::FileContentWire::Read {
                lines: vec!["one".to_owned(), "two".to_owned()],
                truncated: false,
            },
        }),
    );
    // **The hand-off's own fields, where a rename proved invisible to the
    // census.** `context` became `profile` in v7 - the field crosses in this
    // update and in the snapshot's pending asks alike, and a one-sided rename
    // would drive the SHARED profile while the model asked for a named one:
    // nothing parses wrong and the failure is behavioural. This sample is
    // what makes the next such rename a record change.
    payload_sampled.insert(
        "BrowserHandOffPending".to_owned(),
        shape_of(&an_update(SessionUpdate::BrowserHandOffPending {
            key: seat.clone(),
            handoff: forge_primitives::browser::HandOff {
                id: uuid::Uuid::from_u128(7),
                reason: "solve the CAPTCHA".to_owned(),
                tab: 3,
                target: "page-7".to_owned(),
            },
        })),
    );
    // **The terminal wire shapes at v51.** The record samples the three
    // terminal updates so a field the cut removed - `input_expected` on the
    // state a summary carries, and the hand-off's `secret` - cannot come
    // back without moving the record. A rename here would leave the strip
    // and the hand-off card reading fields a frame no longer sends.
    payload_sampled.insert(
        "TerminalChanged".to_owned(),
        shape_of(&an_update(SessionUpdate::TerminalChanged {
            key: seat.clone(),
            terminal: Some(forge_primitives::terminal::TerminalSummary {
                id: 1,
                seat: seat.clone(),
                shell: "/bin/zsh".to_owned(),
                cwd: "/proj".to_owned(),
                cols: 120,
                rows: 30,
                alive: true,
                state: forge_primitives::terminal::TerminalState {
                    running: true,
                    exit: None,
                    source: forge_primitives::terminal::TerminalSource::Exact,
                },
                title: "zsh".to_owned(),
                held: false,
            }),
        })),
    );
    payload_sampled.insert(
        "TerminalHandOffPending".to_owned(),
        shape_of(&an_update(SessionUpdate::TerminalHandOffPending {
            key: seat.clone(),
            handoff: forge_primitives::terminal::TerminalHandOff {
                id: uuid::Uuid::from_u128(7),
                reason: "the sudo password".to_owned(),
                terminal: 1,
            },
        })),
    );
    payload_sampled.insert(
        "TerminalHandOffResolved".to_owned(),
        shape_of(&an_update(SessionUpdate::TerminalHandOffResolved {
            key: seat.clone(),
            id: uuid::Uuid::from_u128(7),
            answer: forge_primitives::terminal::TerminalHandOffAnswer {
                ending: forge_primitives::browser::HandOffEnding::Done,
                source: forge_primitives::browser::HandOffSource::Dock,
                client: Some(9),
            },
        })),
    );
    // **The document hand-off's ask, whose fields a viewer opens by and
    // answers by.** A rename here - the id an answer names, the path a
    // route addresses, the flag deciding whether comments are offered, or
    // the reason the card words its ask from - moves no census line and
    // would leave the ask drawn as a blank, so the sample is what makes the
    // next such rename a record change.
    payload_sampled.insert(
        "DocumentHandOffPending".to_owned(),
        shape_of(&an_update(SessionUpdate::DocumentHandOffPending {
            key: seat.clone(),
            id: uuid::Uuid::new_v4(),
            path: "/proj/docs/readme.md".to_owned(),
            reviewable: true,
            reason: "approve the plan before I cut it".to_owned(),
        })),
    );
    // The ask's resolution: a view that did not answer it closes on the id,
    // and the ending says what happened, so both ride the sample.
    payload_sampled.insert(
        "DocumentHandOffResolved".to_owned(),
        shape_of(&an_update(SessionUpdate::DocumentHandOffResolved {
            key: seat.clone(),
            id: uuid::Uuid::new_v4(),
            ending: forge_primitives::document::DocumentHandOffEnding::Approve {
                review_id: Some("r-1".to_owned()),
                note: Some("ship it".to_owned()),
            },
        })),
    );
    // **The held Slack draft's own payload.** The census covers its variant
    // name and nothing inside it, and `operation` is what the card words its
    // verbs from: a rename there would draw post copy for a delete with
    // nothing red. The resolution's ending rides the pair.
    payload_sampled.insert(
        "SlackPostPending".to_owned(),
        shape_of(&an_update(SessionUpdate::SlackPostPending {
            key: seat.clone(),
            draft: forge_primitives::slack::SlackDraft {
                id: uuid::Uuid::new_v4(),
                workspace: "acme".to_owned(),
                conversation: "C1".to_owned(),
                conversation_label: "acme".to_owned(),
                thread_ts: Some("1758901234.482910".to_owned()),
                text: "hello <@U2> <@U3>".to_owned(),
                operation: forge_primitives::slack::SlackDraftOperation::Delete,
                // Both new fields ride the sample: the card words this line
                // from them, so a rename here would draw an unnamed thread
                // and a raw id with nothing red.
                thread: Some(forge_primitives::slack::SlackThreadName {
                    author: "alice".to_owned(),
                    excerpt: "the staging deploy is green...".to_owned(),
                }),
                tagged: vec![
                    forge_primitives::slack::SlackPerson {
                        id: "U2".to_owned(),
                        name: Some("bob".to_owned()),
                    },
                    forge_primitives::slack::SlackPerson { id: "U3".to_owned(), name: None },
                ],
            },
        })),
    );
    payload_sampled.insert(
        "SlackDraftResolved".to_owned(),
        shape_of(&an_update(SessionUpdate::SlackDraftResolved {
            key: seat.clone(),
            id: uuid::Uuid::new_v4(),
            ending: forge_primitives::slack::SlackDraftEnding::SentBack,
        })),
    );
    // **The models read, whose payload the whole page is drawn from.** The
    // census covers its variant name and nothing inside it: a rename among
    // these - a fact key, a state tag, a source - would move no census line
    // and draw undefined in the page. One of each member rides the sample,
    // because an empty list pins nothing about the rows it would carry.
    payload_sampled.insert(
        "DictateModelsChanged".to_owned(),
        shape_of(&an_update(SessionUpdate::DictateModelsChanged {
            models: DictateModelsSnapshot {
                enabled: true,
                models_dir: Some(PathBuf::from("/tmp/models")),
                speaking: SpeakingStatus {
                    enabled: true,
                    models_dir: Some(PathBuf::from("/tmp/tts-models")),
                    voices: vec!["af_heart".to_owned(), "bf_emma".to_owned()],
                    voice: "bf_emma".to_owned(),
                },
                in_use: vec![InUseModel {
                    role: forge_workspace::DictateRole::Transcribing,
                    file: "cohere-transcribe-03-2026-Q4_K_M.gguf".to_owned(),
                    size: 1_558_162_944,
                    sha256: Some("0ea5".to_owned()),
                    state: DictateModelState::Ready,
                    facts: ModelFacts {
                        quant: Some("Q4_K_M".to_owned()),
                        params: Some(2_049_026_832),
                        license: Some("Apache-2.0".to_owned()),
                        runtime: Some("transcribe.cpp".to_owned()),
                    },
                    catalogue: Some(CatalogueJoin {
                        variant: "cohere-transcribe-03-2026".to_owned(),
                        display_name: "Cohere Transcribe".to_owned(),
                        size_bytes: 1_558_162_944,
                        streaming: false,
                        languages: vec!["en".to_owned()],
                        speed: Some(SpeedFact {
                            machine: "m4-max".to_owned(),
                            backend: "metal".to_owned(),
                            quant: "Q8_0".to_owned(),
                            xrt_wall: 72.9,
                        }),
                    }),
                    from: ActiveFrom::Pin,
                }],
            },
        })),
    );
    // **The home snapshot's own shape, which nothing sampled before v8.** The
    // board renamed a project's `tasks` to `rows` and every census line stayed
    // put: the record pinned the frames and not this payload, so the field a
    // v7 client reads as `undefined` was invisible in the diff a bump is read
    // from. Read as JSON rather than built, because the fixture is the
    // server's own committed snapshot - the same bytes its wire test
    // round-trips.
    payload_sampled.insert(
        "SnapshotHome".to_owned(),
        shape_of(&ServerMessage::Snapshot {
            subject: Subject::Home,
            version: StreamVersion(1),
            data: serde_json::from_str::<Value>(include_str!(
                "../../forge-server/tests/wire_fixtures/home.json"
            ))
            .expect("the home fixture parses"),
            ask: Some(1),
            push: None,
        }),
    );
    // **A pushed whole record's shape.** `ask` is absent and `push` names the
    // cause; the field record must show `push` and a null-free identity, so a
    // rename on either side moves this record.
    payload_sampled.insert(
        "SnapshotPushReplacement".to_owned(),
        shape_of(&ServerMessage::Snapshot {
            subject: Subject::Session(SessionSlot::orchestrator("TestOrg", "proj")),
            version: StreamVersion(1),
            data: json!({ "header": { "seq": 1 } }),
            ask: None,
            push: Some(SnapshotPush::Replacement),
        }),
    );
    payload_sampled.insert(
        "SnapshotPushSession".to_owned(),
        shape_of(&ServerMessage::Snapshot {
            subject: Subject::Session(SessionSlot::orchestrator("TestOrg", "proj")),
            version: StreamVersion(1),
            data: json!({ "header": { "seq": 1 } }),
            ask: None,
            push: Some(SnapshotPush::Session),
        }),
    );
    // **One delta, as the client will read it**: a home patch's outer shape
    // and one list entry's `op`/`id`/`record` vocabulary, which every subject
    // shares. The field set inside a record varies by what moved; this pins
    // the envelope every patch has.
    payload_sampled.insert(
        "PatchHome".to_owned(),
        shape_of(&ServerMessage::Patch {
            subject: Subject::Home,
            version: Some(StreamVersion(2)),
            data: json!({
                "agents": [{
                    "op": "set",
                    "id": { "org": "TestOrg", "project": "proj", "label": "orchestrator" },
                    "record": {
                        "slot": { "org": "TestOrg", "project": "proj", "label": "orchestrator" },
                    },
                }],
            }),
        }),
    );
    // **The seat's delta, which no sample covered.** The same envelope as the
    // home's, but a seat patch carries no version (its stream is numbered by
    // its own frames) and replaces whole fields - so the negative version and
    // the field vocabulary are both pinned here rather than left to a test
    // that would pass with the patch machinery removed.
    payload_sampled.insert(
        "PatchSession".to_owned(),
        shape_of(&ServerMessage::Patch {
            subject: Subject::Session(SessionSlot::orchestrator("TestOrg", "proj")),
            version: None,
            data: json!({
                "reviews": {
                    "threads": { "outcome": "read", "value": [] },
                },
            }),
        }),
    );
    // **The board's own read (#2517)**, the payload the home used to carry:
    // its rows, schedules and connector sets. Read from the server's fixture,
    // the same bytes its wire test round-trips, so a field rename moves this
    // record rather than only the page. One row built from the server's own
    // `BoardRow` rides it, in window-row shape, so the record pins the row's
    // whole key set - the array `waiting_on.on` and the derived `blocks`
    // among them; an empty list pins nothing.
    let mut board_data: Value = serde_json::from_str::<Value>(include_str!(
        "../../forge-server/tests/wire_fixtures/board.json"
    ))
    .expect("the board fixture parses");
    {
        use forge_primitives::tasks::{Task, TaskId, TaskKind, TaskStatus, Waiting, WaitingKind};
        use forge_workspace::board::{BoardRow, Marks};
        let mut row = serde_json::to_value(BoardRow {
            task: Task {
                id: TaskId::from("t-waiter"),
                project_name: "proj".to_owned(),
                subject: "a multi-blocker waiter".to_owned(),
                active_form: None,
                detail: Some("the brief".to_owned()),
                status: TaskStatus::Waiting,
                kind: TaskKind::Finite,
                owner: None,
                parent: None,
                waiting_on: Some(Waiting {
                    kind: Some(WaitingKind::Dependency),
                    detail: None,
                    question: None,
                    on: vec![TaskId::from("t-2"), TaskId::from("t-3")],
                    verification: false,
                    parked: false,
                    replan: false,
                    since: None,
                    raised_at: None,
                    due: None,
                    acknowledged_at: None,
                    snoozed: None,
                    expired_at: None,
                }),
                request: None,
                estimate: None,
                cadence: None,
                rank: None,
                verify: None,
                attested: None,
                reserved: None,
                links: Vec::new(),
                evidence: None,
                version: 1,
                archived_at: None,
                created_at: std::time::SystemTime::UNIX_EPOCH,
                updated_at: std::time::SystemTime::UNIX_EPOCH,
            },
            worked_secs: 0,
            updated_secs_ago: 0,
            owner_live: true,
            wait_secs: None,
            marks: Marks::default(),
            rollup: None,
            parent_subject: None,
            blocks: vec![TaskId::from("t-4")],
            history: Vec::new(),
            history_total: 0,
        })
        .expect("the sampled row encodes");
        let object = row.as_object_mut().expect("the sampled board row encodes as an object");
        object.remove("history");
        object.remove("history_total");
        object.insert("forgotten".to_owned(), Value::Bool(false));
        object
            .get_mut("task")
            .and_then(Value::as_object_mut)
            .expect("the sampled row carries its task object")
            .remove("detail");
        let rows = board_data
            .pointer_mut("/projects/0/rows")
            .and_then(Value::as_array_mut)
            .expect("the board fixture carries projects[0].rows as an array");
        let rows_before = rows.len();
        rows.push(row);
        assert_eq!(
            rows.len(),
            rows_before + 1,
            "the sampled row was appended to the board fixture's rows",
        );
    }
    payload_sampled.insert(
        "SnapshotBoard".to_owned(),
        shape_of(&ServerMessage::Snapshot {
            subject: Subject::Board { org: "TestOrg".to_owned(), name: "proj".to_owned() },
            version: StreamVersion(1),
            data: board_data,
            ask: Some(1),
            push: None,
        }),
    );
    // **The archived read, built from the server's own types.** Its rows are
    // whole `Task`s, unlike the board's window rows, so the client's shelf
    // reads field names this record pins: a rename here is a drawer that
    // draws blank. One row of each shape-bearing member rides the sample; an
    // empty list pins nothing.
    //
    // The second row is a thread blocked on its orchestrator. Its
    // `waiting_on.kind` crosses through the real `WaitingKind`: a renamed
    // wire word fails this sample's decode at runtime (this test panics, and
    // the release build carries the same test), and the value the DECODED
    // task re-serialises to is written into the record below, so a rename
    // that kept an alias for the old spelling still moves the record - the
    // input literal alone would not.
    let orchestrator_wait_task = serde_json::from_value::<forge_primitives::tasks::Task>(json!({
        "id": "t-archived-orchestrator-wait",
        "project_name": "proj",
        "subject": "a thread blocked on its orchestrator",
        "status": "waiting",
        "owner": { "org": "TestOrg", "project": "proj", "label": "w2" },
        "waiting_on": {
            "kind": "orchestrator",
            "detail": null,
            "question": "Should the wire stay additive?",
            "on": [],
            "verification": false
        },
        "version": 1,
        "archived_at": { "secs_since_epoch": 7, "nanos_since_epoch": 0 },
        "created_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
        "updated_at": { "secs_since_epoch": 6, "nanos_since_epoch": 0 }
    }))
    .expect("the archived wait row decodes against the Task type");
    let orchestrator_wait_kind = serde_json::to_value(&orchestrator_wait_task)
        .expect("the decoded wait row encodes")
        .get("waiting_on")
        .and_then(|waiting| waiting.get("kind"))
        .cloned()
        .expect("the decoded wait carries its kind");
    let mut archived_sample = shape_of(&ServerMessage::Snapshot {
        subject: Subject::Archived,
        version: StreamVersion(1),
        ask: Some(1),
        push: None,
        data: serde_json::to_value(ArchivedWire {
            projects: vec![ProjectArchivedWire {
                project: ProjectIdentity { org: "TestOrg".to_owned(), name: "proj".to_owned() },
                rows: vec![
                    serde_json::from_value::<forge_primitives::tasks::Task>(json!({
                        "id": "t-archived",
                        "project_name": "proj",
                        "subject": "a closed row",
                        "status": "completed",
                        "owner": { "org": "TestOrg", "project": "proj", "label": "orchestrator" },
                        "links": [{
                            "kind": "pr",
                            "label": "the change",
                            "target": "https://example.test/pr/1",
                            "state": "merged",
                            "last_check": null,
                            "added_at": { "secs_since_epoch": 1, "nanos_since_epoch": 0 }
                        }],
                        "version": 2,
                        "archived_at": { "secs_since_epoch": 5, "nanos_since_epoch": 0 },
                        "created_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
                        "updated_at": { "secs_since_epoch": 4, "nanos_since_epoch": 0 }
                    }))
                    .expect("the archived sample row decodes against the Task type"),
                    orchestrator_wait_task,
                ],
            }],
            refused: None,
        })
        .expect("the archived read encodes"),
    });
    archived_sample
        .insert("/data/projects[]/rows[]/waiting_on/kind".to_owned(), orchestrator_wait_kind);
    payload_sampled.insert("SnapshotArchived".to_owned(), archived_sample);
    // **The dispatch read's own fields**, which an open agent row reads by
    // hand: the seat and dispatch it asked for, the frames page and the
    // cursor above it, and the state it found.
    payload_sampled.insert(
        "DispatchPage".to_owned(),
        shape_of(&ServerMessage::DispatchPage {
            conversation: seat.clone(),
            dispatch: "toolu_dispatch".to_owned(),
            messages: vec![json!({
                "type": "assistant",
                "uuid": "d1",
                "session_id": "s",
                "parent_tool_use_id": "toolu_dispatch",
                "message": {
                    "id": "m-d1",
                    "role": "assistant",
                    "model": "claude-opus-5",
                    "content": [{"type": "text", "text": "child"}],
                },
            })],
            cursor: Some("u:d1".to_owned()),
            state: DispatchPageState::Frames,
        }),
    );
    payload_sampled.insert(
        "DispatchFrame".to_owned(),
        shape_of(&ServerMessage::DispatchFrame {
            conversation: seat.clone(),
            dispatch: "toolu_dispatch".to_owned(),
            msg: Box::new(sample_message()),
        }),
    );
    // The numbered placeholder a seat subscriber receives in place of a
    // parented frame: the key it routes by and no frame content.
    payload_sampled.insert(
        "DispatchElided".to_owned(),
        shape_of(&an_update(SessionUpdate::DispatchElided { key: seat.clone() })),
    );

    json!({
        "server_message": named(SERVER_MESSAGE_VARIANTS),
        "session_update": named(SESSION_UPDATE_VARIANTS),
        "subject": named(SUBJECT_VARIANTS),
        "command": named(COMMAND_VARIANTS),
        "client_message": named(CLIENT_MESSAGE_VARIANTS),
        "payload_sampled": payload_sampled,
        "client_sampled": client_sampled(),
        "command_sampled": command_sampled(&seat),
        "binary_frames": binary_frame_record(),
    })
}

/// The commands a client writes by hand, and the fields it writes them with.
///
/// One review thread, for the command sample that names the write's fields.
fn a_review_thread_for_sample() -> forge_primitives::review::ReviewThread {
    forge_primitives::review::ReviewThread {
        id: "t1".to_owned(),
        anchor: forge_primitives::review::ReviewAnchor {
            path: "src/a.rs".to_owned(),
            side: forge_primitives::review::ReviewSide::New,
            line: 1,
            content_hash: 1,
            context: Vec::new(),
            base_ref: "main".to_owned(),
            html: None,
        },
        comments: Vec::new(),
        status: forge_primitives::review::ReviewStatus::Open,
        created_at: String::new(),
        updated_at: String::new(),
        commit: None,
    }
}

/// The commands a client writes by hand, and the fields it writes them with.
///
/// A `Command` rides INSIDE a `client_message`, so the census above pins only
/// its name - a field renamed on the server would leave a client's own literal
/// writing a key nothing reads, with every suite green on both sides.
///
/// The two commands carrying the connection's own stamp are sampled,
/// because neither may cross it: a `serde(skip)` dropped from one would
/// put a transport-side token on this wire with every suite otherwise green.
fn command_sampled(seat: &SessionSlot) -> BTreeMap<String, BTreeMap<String, Value>> {
    let mut sampled: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    let sample = |command: Command| {
        let mut shape = Shape::default();
        shape.record(&serde_json::to_value(command).expect("a command encodes"), "");
        shape
            .paths
            .iter()
            .map(|(path, keys)| (path.clone(), json!(keys.iter().collect::<Vec<_>>())))
            .collect()
    };
    sampled.insert(
        "DictateStream".to_owned(),
        sample(Command::DictateStream {
            key: seat.clone(),
            options: forge_workspace::DictateAxes::default(),
            surface: None,
            initiator: None,
        }),
    );
    sampled.insert(
        "DictateStop".to_owned(),
        sample(Command::DictateStop { key: seat.clone(), submit: true, initiator: None }),
    );
    // The board's own two hand-written presses (#2423): the page writes
    // `project`, `id` and `reserved` by hand, so a rename here would leave
    // its literal writing a key nothing reads with every suite green.
    sampled.insert(
        "TaskReopen".to_owned(),
        sample(Command::TaskReopen { project: "proj".to_owned(), id: "t-1".to_owned() }),
    );
    sampled.insert(
        "TaskReserve".to_owned(),
        sample(Command::TaskReserve {
            project: "proj".to_owned(),
            id: "t-1".to_owned(),
            reserved: true,
        }),
    );
    // **The person's own acts on the window**, written by hand in the page:
    // an ack, a snooze and the last-look stamp. A rename on either side
    // would leave the literal writing a key nothing reads, silently.
    sampled.insert(
        "TaskAck".to_owned(),
        sample(Command::TaskAck { project: "proj".to_owned(), id: "t-1".to_owned() }),
    );
    sampled.insert(
        "TaskSnooze".to_owned(),
        sample(Command::TaskSnooze {
            project: "proj".to_owned(),
            id: "t-1".to_owned(),
            until: "1h".to_owned(),
        }),
    );
    sampled
        .insert("BoardSeen".to_owned(), sample(Command::BoardSeen { project: "proj".to_owned() }));
    // **The held vault call's answer**, which the dock writes by hand: the
    // unlock material lives INSIDE `answer`; a rename of `answer`, `decision`,
    // `master_password` or `two_factor` would leave the client's literal
    // writing a key nothing reads, with both sides' suites green.
    sampled.insert(
        "RespondVaultAsk".to_owned(),
        sample(Command::RespondVaultAsk {
            key: seat.clone(),
            id: uuid::Uuid::new_v4(),
            answer: forge_primitives::vault::VaultAskAnswer {
                decision: forge_primitives::vault::VaultAskDecision::Approve,
                master_password: Some("sample".to_owned()),
                two_factor: Some("123456".to_owned()),
                released: Some(forge_primitives::vault::VaultReleased {
                    refresh_token: "sample-refresh".to_owned(),
                    user_key: "sample-user-key".to_owned(),
                }),
            },
        }),
    );
    // **The vault's app-level commands**, which the client writes by hand:
    // the enrolment's `enrolment`/`device`/`purpose`/`blob`, the release and
    // revoke's two names, and the material request. A rename would leave the
    // client's literal writing a key nothing reads with both sides' suites
    // green.
    sampled.insert(
        "BiometricEnrol".to_owned(),
        sample(Command::BiometricEnrol {
            enrolment: uuid::Uuid::new_v4(),
            device: "this device".to_owned(),
            purpose: "vault".to_owned(),
            blob: "c2FtcGxl".to_owned(),
            respond: None,
            initiator: None,
        }),
    );
    sampled.insert(
        "BiometricRewrite".to_owned(),
        sample(Command::BiometricRewrite {
            enrolment: uuid::Uuid::new_v4(),
            purpose: "vault".to_owned(),
            blob: "c2FtcGxl".to_owned(),
            respond: None,
        }),
    );
    sampled.insert(
        "BiometricRelease".to_owned(),
        sample(Command::BiometricRelease {
            enrolment: uuid::Uuid::new_v4(),
            purpose: "vault".to_owned(),
            respond: None,
            initiator: None,
        }),
    );
    sampled.insert(
        "BiometricRevoke".to_owned(),
        sample(Command::BiometricRevoke {
            enrolment: uuid::Uuid::new_v4(),
            purpose: Some("vault".to_owned()),
            initiator: None,
        }),
    );
    sampled.insert(
        "VaultEnrolmentMaterial".to_owned(),
        sample(Command::VaultEnrolmentMaterial { respond: None, initiator: None }),
    );
    sampled.insert("VaultLock".to_owned(), sample(Command::VaultLock));
    // The vault's direct unlock, which the client writes by hand: a rename of
    // `password`, `two_factor` or `released` would leave its literal writing a
    // key nothing reads with both sides' suites green.
    sampled.insert(
        "VaultUnlock".to_owned(),
        sample(Command::VaultUnlock {
            password: Some("sample".to_owned()),
            two_factor: Some("123456".to_owned()),
            released: Some(forge_primitives::vault::VaultReleased {
                refresh_token: "sample-refresh".to_owned(),
                user_key: "sample-user-key".to_owned(),
            }),
            respond: None,
            initiator: None,
        }),
    );
    // **The held Slack draft's answer**, which the dock writes by hand: a
    // rename of `answer` or of the send-back's own `note` would leave the
    // client's literal writing a key nothing reads, with both sides' suites
    // green.
    sampled.insert(
        "RespondSlackPost".to_owned(),
        sample(Command::RespondSlackPost {
            key: seat.clone(),
            id: uuid::Uuid::new_v4(),
            answer: forge_primitives::slack::SlackDraftAnswer::SendBack {
                note: "say staging".to_owned(),
            },
        }),
    );
    // **The prompt's own press id, and the review write's seat and words**
    // (#1583, #2283): the page writes all three by hand, so a rename here
    // would leave its literal writing a key nothing reads, with both sides'
    // suites green.
    sampled.insert(
        "PromptUnder".to_owned(),
        sample(Command::PromptUnder {
            key: seat.clone(),
            text: "hello".to_owned(),
            attachments: Vec::new(),
            uuid: "u1".to_owned(),
            source: forge_workspace::PromptSource::You,
            dispatch_id: Some(1),
        }),
    );
    sampled.insert(
        "UpsertReviewThread".to_owned(),
        sample(Command::UpsertReviewThread {
            project: "proj".to_owned(),
            branch: "b".to_owned(),
            thread: a_review_thread_for_sample(),
            origin: Some(seat.clone()),
            sent_words: Some("why this?".to_owned()),
            respond: None,
        }),
    );
    // **The share's begin**, which the shell writes by hand: the seat, the
    // files, and each file's own `name`/`size`/`mime`. A rename here would
    // leave the shell's literal writing a key nothing reads, with both sides'
    // suites green.
    sampled.insert(
        "FileUploadBegin".to_owned(),
        sample(Command::FileUploadBegin {
            key: seat.clone(),
            files: vec![forge_workspace::FileDecl {
                name: "photo.jpg".to_owned(),
                size: 5,
                mime: Some("image/jpeg".to_owned()),
            }],
        }),
    );
    // **A resume and an end are written by hand too**: each names its upload
    // by `upload_id`, and a rename here would leave the shell's literal
    // writing a key nothing reads.
    sampled.insert(
        "FileUploadResume".to_owned(),
        sample(Command::FileUploadResume { key: seat.clone(), upload_id: 7 }),
    );
    sampled.insert(
        "FileUploadEnd".to_owned(),
        sample(Command::FileUploadEnd { key: seat.clone(), upload_id: 7 }),
    );
    sampled
}

/// The binary frames' byte-level contract, asserted and then recorded.
///
/// A frame is raw bytes rather than a serde enum, so this pins the things a
/// reader can check about it: the header lengths and caps the server enforces,
/// the kind tags, and a fixed vector per kind whose BYTES decode to what they
/// carry - which is what pins byte order and scaling for the samples, and byte
/// order for an image's id, together. The server only decodes, so the fixtures
/// run that way.
fn binary_frame_record() -> Value {
    use forge_server::transport::frame::{
        self, FILE_CHUNK_HEADER_BYTES, HEADER_BYTES, MAX_FILE_CHUNK_BYTES, MAX_PAYLOAD_BYTES,
    };

    // The dictation fixture: one of each interesting sample, little-endian
    // i16 on the wire. A big-endian read of these bytes, or a /32767 scale,
    // moves the decoded samples and fails the assertion below.
    const AUDIO: &[i16] = &[0, 16384, -32768, 8192, -8192, 32767, -16384, 4096];

    // Every kind, one list expanded twice: the `match` has no wildcard arm,
    // so a kind added or removed is a compile error here before it is a
    // failing record.
    let kinds: Vec<Value> = [
        frame::Kind::Dictation,
        frame::Kind::BrowserFrame,
        frame::Kind::BrowserAudio,
        frame::Kind::TerminalOutput,
        frame::Kind::TerminalInput,
        frame::Kind::FileChunk,
    ]
    .into_iter()
    .map(|kind| {
        let name = match kind {
            frame::Kind::Dictation => "Dictation",
            frame::Kind::BrowserFrame => "BrowserFrame",
            frame::Kind::BrowserAudio => "BrowserAudio",
            frame::Kind::TerminalOutput => "TerminalOutput",
            frame::Kind::TerminalInput => "TerminalInput",
            frame::Kind::FileChunk => "FileChunk",
        };
        json!({ "name": name, "tag": kind.tag() })
    })
    .collect();

    let mut dictation = vec![frame::Kind::Dictation.tag()];
    for sample in AUDIO {
        dictation.extend_from_slice(&sample.to_le_bytes());
    }
    let samples: Vec<f32> = AUDIO.iter().map(|&s| f32::from(s) / 32768.0).collect();
    assert_eq!(
        frame::decode(&dictation).expect("the recorded fixture is a frame this server takes"),
        frame::Frame::Audio(samples.clone()),
        "the recorded fixture's bytes must decode to the samples they carry"
    );

    // **The browser frame is the server's to send.** Its tag is recorded so a
    // client decodes the right one, and a client SENDING one is refused - the
    // host is the only encoder.
    let mut browser = vec![frame::Kind::BrowserFrame.tag()];
    browser.extend_from_slice(&[1, 2, 3]);
    assert_eq!(
        frame::decode(&browser),
        Err(frame::Refusal::ServerOnly(frame::Kind::BrowserFrame.tag())),
        "a browser frame from a client is refused, not decoded"
    );

    // **The two server-sent shapes a client parses by hand.** Its Rust half
    // splits an 18-byte browser-frame header and a 13-byte audio header; this
    // record pins the exact bytes, so a header that grows moves the contract
    // instead of silently shifting every scanline a client reads.
    let mut server_frame = vec![frame::Kind::BrowserFrame.tag()];
    server_frame.extend_from_slice(&5u16.to_le_bytes()); // profile
    server_frame.extend_from_slice(&2u16.to_le_bytes()); // tab
    server_frame.extend_from_slice(&7u32.to_le_bytes()); // seq
    server_frame.extend_from_slice(&1280u16.to_le_bytes()); // width
    server_frame.extend_from_slice(&720u16.to_le_bytes()); // height
    server_frame.push(1); // format: WebP
    server_frame.push(1); // key
    server_frame.extend_from_slice(&640u16.to_le_bytes()); // the page's own width
    server_frame.extend_from_slice(&360u16.to_le_bytes()); // and height
    server_frame.extend_from_slice(&[9, 8, 7]); // the encoded payload

    let mut server_audio = vec![frame::Kind::BrowserAudio.tag()];
    server_audio.extend_from_slice(&5u16.to_le_bytes()); // profile
    server_audio.extend_from_slice(&2u16.to_le_bytes()); // tab
    server_audio.extend_from_slice(&9u32.to_le_bytes()); // seq
    server_audio.extend_from_slice(&48_000u32.to_le_bytes()); // sample rate
    server_audio.push(2); // channels
    for sample in [1_i16, -1, 0] {
        server_audio.extend_from_slice(&sample.to_le_bytes());
    }

    // **A file chunk is a client's**, and the offset is what the server
    // writes at: a field that moved here is a file with a hole rather than
    // an error, so the exact bytes are pinned.
    let mut file_chunk = vec![frame::Kind::FileChunk.tag()];
    file_chunk.extend_from_slice(&7u64.to_le_bytes()); // upload
    file_chunk.extend_from_slice(&2u16.to_le_bytes()); // file
    file_chunk.extend_from_slice(&12u32.to_le_bytes()); // offset
    file_chunk.extend_from_slice(b"hi");
    assert_eq!(
        frame::decode(&file_chunk).expect("the recorded fixture is a frame this server takes"),
        frame::Frame::FileChunk { upload_id: 7, file_index: 2, offset: 12, bytes: b"hi".to_vec() },
        "the recorded fixture's bytes must decode to the chunk they carry"
    );
    // A chunk with no header is refused rather than read as an empty one.
    let short_chunk = vec![frame::Kind::FileChunk.tag(), 1, 2, 3];
    assert_eq!(frame::decode(&short_chunk), Err(frame::Refusal::ShortFileChunk(3)));

    json!({
        "header_bytes": HEADER_BYTES,
        "max_payload_bytes": MAX_PAYLOAD_BYTES,
        "file_chunk_header_bytes": FILE_CHUNK_HEADER_BYTES,
        "max_file_chunk_bytes": MAX_FILE_CHUNK_BYTES,
        "kinds": kinds,
        "fixtures": {
            "dictation": { "hex": hex_of(&dictation), "samples": samples },
            "browser_frame": {
                "hex": hex_of(&browser),
                "refusal": frame::Refusal::ServerOnly(frame::Kind::BrowserFrame.tag()).reason(),
            },
            // **A declared contract, not a capture.** These two are built
            // here from the documented header layout, so a field renamed or
            // reordered fails this fixture; the host's own round-trip tests
            // cover what its encoder really writes.
            // 1 tag byte, then the client's 18-byte header, then the payload.
            "browser_frame_from_server": {
                "hex": hex_of(&server_frame),
                "header_bytes": 19,
                "fields": {
                    "profile": 5, "tab": 2, "seq": 7, "width": 1280, "height": 720,
                    "format": 1, "key": true, "page_width": 640, "page_height": 360,
                },
            },
            // 1 tag byte, then the client's 13-byte header, then samples.
            "browser_audio": {
                "hex": hex_of(&server_audio),
                "header_bytes": 14,
                "fields": {
                    "profile": 5, "tab": 2, "seq": 9, "sample_rate": 48_000,
                    "channels": 2, "samples": [1, -1, 0],
                },
            },
            // 1 tag byte, then the upload, the file and the offset, then the
            // bytes.
            "file_chunk": {
                "hex": hex_of(&file_chunk),
                "header_bytes": FILE_CHUNK_HEADER_BYTES,
                "fields": { "upload_id": 7, "file_index": 2, "offset": 12, "bytes": "hi" },
            },
            "file_chunk_short": {
                "hex": hex_of(&short_chunk),
                "refusal": frame::Refusal::ShortFileChunk(3).reason(),
            },
        },
    })
}

/// A byte vector as one hex string.
fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The client messages a client writes by hand, and the fields it writes them
/// with.
///
/// The census above pins only their tags, and a tag is what a rename moves -
/// but a field renamed on the server would leave a client's own literal
/// writing a key nothing reads, with both suites green. `browser_answer` is
/// the one with fields on both sides of the wire: the parts, an image part's
/// mime type, and the failure arm - and `subscribe` is where the browser
/// capability is declared.
fn client_sampled() -> BTreeMap<String, BTreeMap<String, Value>> {
    let mut sampled: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    let sample = |message: ClientMessage| {
        let mut shape = Shape::default();
        shape.record(&serde_json::to_value(message).expect("a message encodes"), "");
        shape
            .paths
            .iter()
            .map(|(path, keys)| (path.clone(), json!(keys.iter().collect::<Vec<_>>())))
            .collect()
    };
    sampled.insert(
        "BrowserView".to_owned(),
        sample(ClientMessage::BrowserView {
            seat: SessionSlot::orchestrator("TestOrg", "proj"),
            tab: Some(3),
            reply_to: Some(1),
        }),
    );
    // **The rotation claim**, which the page writes by hand: the device id it
    // minted and the purpose it sealed. A rename here fails nothing until a
    // rotation reaches no device.
    sampled.insert(
        "VaultEnrolmentClaim".to_owned(),
        sample(ClientMessage::VaultEnrolmentClaim {
            enrolment: "0192e1c0-0000-7000-8000-0000000000cc".to_owned(),
            purpose: "vault".to_owned(),
        }),
    );
    sampled.insert("BrowserDetach".to_owned(), sample(ClientMessage::BrowserDetach));
    // The controller's surface size: the page writes these fields by hand,
    // so a rename fails nothing until a resize never lands.
    sampled.insert(
        "BrowserResize".to_owned(),
        sample(ClientMessage::BrowserResize { width: 1600, height: 1200, scale: 2.0 }),
    );
    // The strip's asks: the page writes these fields by hand through the
    // shell, so a rename fails nothing until a row never lists.
    sampled.insert(
        "BrowserTabs".to_owned(),
        sample(ClientMessage::BrowserTabs {
            seat: SessionSlot::orchestrator("TestOrg", "proj"),
            reply_to: Some(2),
        }),
    );
    sampled.insert(
        "BrowserInput".to_owned(),
        sample(ClientMessage::BrowserInput {
            seq: 1,
            event: forge_primitives::browser::BrowserInputEvent::Mouse {
                action: forge_primitives::browser::MouseAction::Press,
                x: 1.0,
                y: 2.0,
                button: 0,
                clicks: 1,
                modifiers: forge_primitives::browser::InputModifiers::default(),
            },
        }),
    );
    sampled.insert(
        "Subscribe".to_owned(),
        sample(ClientMessage::Subscribe {
            what: Subject::Home,
            answering: false,
            review: false,
            ask: 1,
        }),
    );
    // The repair ask, for the subscribe's reason: a client writes these fields
    // by hand, and a rename fails nothing until a gap is never filled.
    sampled.insert(
        "SeatRange".to_owned(),
        sample(ClientMessage::SeatRange {
            slot: SessionSlot::orchestrator("TestOrg", "proj"),
            epoch: Some(forge_primitives::SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45")),
            from: 1,
            to: 4,
            ask: 2,
        }),
    );
    // A document read's ask: the page writes these fields by hand, so a
    // rename here fails nothing until the viewer reads a document with a
    // key nothing on the server reads - and the seat is what the path
    // resolves against.
    sampled.insert(
        "DocumentRead".to_owned(),
        sample(ClientMessage::DocumentRead {
            session: SessionSlot::orchestrator("TestOrg", "proj"),
            path: "docs/readme.md".to_owned(),
            reviewable: true,
        }),
    );
    // The file-content ask, for the same reason: the page writes these
    // fields by hand, and a rename here is a read nothing answers.
    sampled.insert(
        "FileContent".to_owned(),
        sample(ClientMessage::FileContent {
            session: SessionSlot::orchestrator("TestOrg", "proj"),
            path: "src/a.rs".to_owned(),
            sha: None,
        }),
    );
    // **The page's own perf batch.** The page writes `records` by hand, so a
    // rename here leaves a batch nothing on the server reads, with both
    // suites green.
    sampled.insert(
        "ClientPerf".to_owned(),
        sample(ClientMessage::ClientPerf {
            records: vec![json!({"schema": "forge-perf/v1", "kind": "frame", "ts_ms": 3})],
        }),
    );
    // **The dispatch read and watch frames**, which an open agent row writes
    // by hand: a rename in either leaves the row loading for ever with every
    // suite green.
    sampled.insert(
        "Dispatch".to_owned(),
        sample(ClientMessage::Dispatch {
            conversation: SessionSlot::orchestrator("TestOrg", "proj"),
            dispatch: "toolu_dispatch".to_owned(),
            before: Some("u:d1".to_owned()),
            turns: 20,
        }),
    );
    sampled.insert(
        "WatchDispatch".to_owned(),
        sample(ClientMessage::WatchDispatch {
            conversation: SessionSlot::orchestrator("TestOrg", "proj"),
            dispatch: "toolu_dispatch".to_owned(),
            watch: true,
        }),
    );
    sampled
}

/// An enum's variants, each against the wire name it encodes as.
fn named(variants: &[&str]) -> BTreeMap<String, String> {
    variants.iter().map(|rust_name| ((*rust_name).to_owned(), wire_name(rust_name))).collect()
}

/// One update as the wire's frame carries it, numbered like a seat's frame:
/// the shape every payload sample below is taken through.
fn an_update(update: SessionUpdate) -> ServerMessage {
    ServerMessage::Update { update: Box::new(update), seq: Some(1), span: 1 }
}

/// One sample frame's path-and-key shape, as the record writes it.
fn shape_of(frame: &ServerMessage) -> BTreeMap<String, Value> {
    let mut shape = Shape::default();
    shape.record(&serde_json::to_value(frame).expect("the sample encodes"), "");
    shape
        .paths
        .iter()
        .map(|(path, keys)| (path.clone(), json!(keys.iter().collect::<Vec<_>>())))
        .collect()
}

/// The `Message` field surface the chat fold reads, drawn from
/// [`CHAT_SAMPLES`].
///
/// The socket re-sends the decoded struct unchanged inside `chat_appended`,
/// so this pins the key set a fold sees for each sampled shape. Each sample
/// must decode to a `DecodedLine::Message`; a malformed sample fails loudly
/// at record generation rather than shrinking the record quietly.
fn chat_record() -> Shape {
    let mut shape = Shape::default();
    for (at, line) in CHAT_SAMPLES.iter().enumerate() {
        let message = match decode_dispatch(line, (at + 1) as u64) {
            DecodedLine::Message(message) => message,
            other => panic!("CHAT_SAMPLES[{at}] must decode to a Message, got {other:?}"),
        };
        let encoded = serde_json::to_value(&message).expect("a sampled message encodes");
        shape.record(&encoded, "");
    }
    shape
}

fn contract() -> Contract {
    let chat = chat_record();
    let mut chat_body: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (path, keys) in &chat.paths {
        chat_body.insert(path.as_str(), keys.iter().map(String::as_str).collect());
    }
    let chat_body = serde_json::to_string_pretty(&chat_body).expect("the chat record renders");

    let frames_record = frames_record();

    // **Read off the record rather than written beside it.** A literal here
    // is a denominator asserted rather than measured: adding a third sampled
    // payload moved the record and left the printed line still saying one,
    // which is the same defect as a counter that reads a shape it did not
    // build.
    let payload_frames_sampled: Vec<String> = frames_record
        .get("payload_sampled")
        .and_then(Value::as_object)
        .map(|sampled| sampled.keys().cloned().collect())
        .unwrap_or_default();

    // Of those, the ones that are an `SessionUpdate`. **Both figures print**:
    // the map's own total is what a sample for another enum moves, and the
    // update count is the one with a denominator of its own. Reporting only
    // the second left a sample added for `ServerMessage` moving the record
    // with the printed line unchanged.
    let update_payload_sampled: Vec<String> = payload_frames_sampled
        .iter()
        .filter(|name| SESSION_UPDATE_VARIANTS.contains(&name.as_str()))
        .cloned()
        .collect();

    let frames = serde_json::to_string_pretty(&frames_record).expect("the frame record renders");

    Contract {
        records: vec![
            ("frames.json", format!("{frames}\n")),
            ("chat.json", format!("{chat_body}\n")),
        ],
        frames: vec![
            ("server_message", SERVER_MESSAGE_VARIANTS.len()),
            ("session_update", SESSION_UPDATE_VARIANTS.len()),
            ("subject", SUBJECT_VARIANTS.len()),
            ("command", COMMAND_VARIANTS.len()),
            ("client_message", CLIENT_MESSAGE_VARIANTS.len()),
        ],
        update_payload_sampled,
        payload_frames_sampled,
        chat_keys: chat.keys(),
        chat_paths: chat.paths(),
        chat_nulls: chat.nulls.len(),
        chat_empty_arrays: chat.empty_arrays.len(),
    }
}

#[test]
fn the_committed_socket_contract_is_still_what_the_server_emits() {
    let built = contract();
    report(&built);
    if let Err(degraded) = floors(&built) {
        panic!("{degraded}");
    }

    let mut drifted: Vec<String> = Vec::new();
    for (name, body) in &built.records {
        let path = record_path(name);
        match std::fs::read_to_string(&path) {
            Ok(committed) if committed == *body => {}
            Ok(committed) => drifted.push(describe_drift(name, &committed, body)),
            // A record that is there and unreadable is a different fault from
            // one that is missing, and the error says which.
            Err(error) => drifted.push(format!(
                "{name}: cannot be read at {} ({error}), so nothing was compared",
                path.display()
            )),
        }
    }

    assert!(
        drifted.is_empty(),
        "the socket contract moved and the record was not regenerated.\n\
         Regenerate with `just conformance-record-socket`, then read the diff against the \
         client: a field renamed here is a page that draws blank.\n\n{}",
        drifted.join("\n\n")
    );
}

/// What this run pinned. Printed rather than asserted silently, because a
/// coverage number nobody sees is the same as not having one.
fn report(built: &Contract) {
    let classified: usize = built.frames.iter().map(|(_, count)| count).sum();
    let per_enum = built
        .frames
        .iter()
        .map(|(name, count)| format!("{name} {count}"))
        .collect::<Vec<_>>()
        .join(" / ");
    eprintln!(
        "socket contract: frames {classified} classified ({per_enum}) | \
         payload frames sampled {} (update payloads {} of {}) | \
         chat payload {} keys over {} paths, {} null, {} empty collections",
        built.payload_frames_sampled.len(),
        built.update_payload_sampled.len(),
        SESSION_UPDATE_VARIANTS.len(),
        built.chat_keys,
        built.chat_paths,
        built.chat_nulls,
        built.chat_empty_arrays,
    );
}

/// The floor. A record that lost its rows compares equal to less and would
/// otherwise report exactly as clean as a full one.
///
/// Run by the writer as well as the reader, so a degraded record fails where
/// it is made rather than only where it is read.
fn floors(built: &Contract) -> Result<(), String> {
    for (enum_name, count) in &built.frames {
        if *count == 0 {
            return Err(format!(
                "the {enum_name} census classified no variants, so every check over it is \
                 asserting against an empty set"
            ));
        }
    }
    // A floor, not just non-zero: losing a sample (the hook_started frame
    // that keeps the hook keys pinned, for one) would otherwise shrink the
    // record with nothing red. Raise the floor when the sample set grows.
    if built.chat_paths < 72 || built.chat_keys < 488 {
        return Err(format!(
            "the chat record carries {} paths and {} keys, fewer than the 72 paths and 488 keys \
             the sample set covers, so a sample was dropped and its record coverage went with \
             it",
            built.chat_paths, built.chat_keys,
        ));
    }
    // The sampled counts have a floor for the same reason the others do, and
    // this one had none: a map holding no update payload printed `sampled 0
    // of 56`, which reads as a measurement rather than as a record that
    // samples nothing. The writer runs these, so it is what stops a
    // sample-free record reaching disk.
    if built.payload_frames_sampled.is_empty() {
        return Err("the record samples no payload frame at all, so every count it prints is a \
             denominator against nothing"
            .to_owned());
    }
    if built.update_payload_sampled.is_empty() {
        return Err(
            "the record samples no UPDATE payload, so the `N of 56` it prints is a denominator \
             against nothing - which reads as a measurement rather than as a record that samples \
             none"
                .to_owned(),
        );
    }
    Ok(())
}

/// The floor's own red path: a record below the 72-path or 488-key minimum is
/// refused, so a flipped comparison or a dropped term cannot pass quietly.
#[test]
fn the_chat_floor_refuses_a_shrunk_record() {
    let record = |paths: usize, keys: usize| Contract {
        records: Vec::new(),
        frames: Vec::new(),
        update_payload_sampled: vec!["SessionUpdate".to_owned()],
        payload_frames_sampled: vec!["SessionUpdate".to_owned()],
        chat_keys: keys,
        chat_paths: paths,
        chat_nulls: 0,
        chat_empty_arrays: 0,
    };
    let paths_err = floors(&record(71, 488)).expect_err("71 paths is below the 72-path floor");
    assert!(
        paths_err.contains("71 paths") && paths_err.contains("72 paths"),
        "the error names both counts: {paths_err}"
    );
    let keys_err = floors(&record(72, 487)).expect_err("487 keys is below the 488-key floor");
    assert!(
        keys_err.contains("487 keys") && keys_err.contains("488 keys"),
        "the error names both counts: {keys_err}"
    );
    assert!(floors(&record(72, 488)).is_ok(), "the floor itself is accepted");
}

/// Which lines moved, so a failure names the field rather than the file.
///
/// The totals come first because they are the load-bearing number: a rename
/// that ALSO stops a frame decoding does not read as one name swapped for
/// another, it reads as a whole payload leaving the corpus and a generic
/// bucket arriving in its place. Without the totals that shape is invisible,
/// and a total of zero for a record full of names is worse than no total.
fn describe_drift(name: &str, committed: &str, fresh: &str) -> String {
    let committed_lines: BTreeSet<&str> = committed.lines().collect();
    let fresh_lines: BTreeSet<&str> = fresh.lines().collect();
    let gone: Vec<&&str> = committed_lines.difference(&fresh_lines).take(12).collect();
    let added: Vec<&&str> = fresh_lines.difference(&committed_lines).take(12).collect();
    format!(
        "{name}: {} name(s) pinned -> {}\n  {} line(s) gone:  {gone:#?}\n  {} line(s) added: {added:#?}",
        pinned(committed),
        pinned(fresh),
        committed_lines.difference(&fresh_lines).count(),
        fresh_lines.difference(&committed_lines).count(),
    )
}

/// How many names a record pins. `unreadable` when the JSON will not parse,
/// which must not read as "nothing pinned".
///
/// **Walked rather than matched against the shapes it happens to have.** An
/// earlier version of this counted one shape and returned zero for the
/// other, which is a denominator that lies quietly; a shallow version of the
/// same mistake then counted the census sections of `frames.json` and missed
/// the payload section nested one level deeper. A name is a string, a list
/// of names is an array, and everything else is a container to descend.
fn pinned(body: &str) -> String {
    fn count(value: &Value) -> usize {
        match value {
            Value::Array(names) => names.len(),
            Value::String(_) => 1,
            Value::Object(entries) => entries.values().map(count).sum(),
            _ => 0,
        }
    }
    match serde_json::from_str::<Value>(body) {
        Ok(value) => count(&value).to_string(),
        Err(_) => "unreadable".to_owned(),
    }
}

/// **The dispatch read and watch frames cross as their wire names, and the
/// dispatch page carries what the client reads by hand.** The page builds
/// both requests itself, so a rename on either side fails nothing until an
/// open agent row never loads - pinned both ways: what the server writes,
/// and that the exact frames the page hands the socket decode back.
#[test]
fn a_dispatch_read_and_watch_cross_as_their_wire_names() {
    let seat = seat();
    let dispatch_frame = json!({
        "kind": "dispatch",
        "conversation": { "org": "TestOrg", "project": "proj", "label": "orchestrator" },
        "dispatch": "toolu_dispatch",
        "before": "u:d1",
        "turns": 20,
    });
    let decoded: ClientMessage =
        serde_json::from_value(dispatch_frame.clone()).expect("the dispatch frame parses");
    match &decoded {
        ClientMessage::Dispatch { conversation, dispatch, before, turns } => {
            assert_eq!(conversation, &seat);
            assert_eq!(dispatch, "toolu_dispatch");
            assert_eq!(before.as_deref(), Some("u:d1"));
            assert_eq!(*turns, 20);
        }
        other => panic!("a dispatch decoded as {other:?}"),
    }
    assert_eq!(
        serde_json::to_value(&decoded).expect("the dispatch frame re-encodes"),
        dispatch_frame,
    );

    let watch_frame = json!({
        "kind": "watch_dispatch",
        "conversation": { "org": "TestOrg", "project": "proj", "label": "orchestrator" },
        "dispatch": "toolu_dispatch",
        "watch": true,
    });
    let decoded: ClientMessage =
        serde_json::from_value(watch_frame.clone()).expect("the watch frame parses");
    match &decoded {
        ClientMessage::WatchDispatch { conversation, dispatch, watch } => {
            assert_eq!(conversation, &seat);
            assert_eq!(dispatch, "toolu_dispatch");
            assert!(watch);
        }
        other => panic!("a watch decoded as {other:?}"),
    }
    assert_eq!(serde_json::to_value(&decoded).expect("the watch frame re-encodes"), watch_frame,);

    // All three states cross under their snake_case words.
    for (state, word) in [
        (DispatchPageState::Frames, "frames"),
        (DispatchPageState::Empty, "empty"),
        (DispatchPageState::Unavailable, "unavailable"),
    ] {
        let encoded = serde_json::to_value(state).expect("a dispatch state encodes");
        assert_eq!(encoded, json!(word), "a dispatch page state's wire word");
    }

    let page = ServerMessage::DispatchPage {
        conversation: seat.clone(),
        dispatch: "toolu_dispatch".to_owned(),
        messages: vec![json!({"type": "assistant", "uuid": "d1"})],
        cursor: Some("u:d1".to_owned()),
        state: DispatchPageState::Frames,
    };
    let encoded = serde_json::to_value(&page).expect("the page encodes");
    assert_eq!(encoded["kind"], "dispatch_page");
    assert_eq!(encoded["state"], "frames");
    assert_eq!(encoded["cursor"], "u:d1");
    assert_eq!(encoded["dispatch"], "toolu_dispatch");

    let live = ServerMessage::DispatchFrame {
        conversation: seat,
        dispatch: "toolu_dispatch".to_owned(),
        msg: Box::new(sample_message()),
    };
    let encoded = serde_json::to_value(&live).expect("the dispatch frame encodes");
    assert_eq!(encoded["kind"], "dispatch_frame");
    assert_eq!(encoded["dispatch"], "toolu_dispatch");
    assert!(encoded["msg"].is_object(), "the msg crosses as the CLI's frame");
}

/// Writes the records from the current code. Run deliberately:
/// `just conformance-record-socket`.
///
/// **What this writes is only what the code currently emits**, so a record
/// produced here pins the present shape and a wrong one equally. Each has to
/// be READ against the intended shape before it is committed; generating one
/// is not the work. The floors run here too, so a degraded record fails at
/// the write rather than in whichever run reads it next.
///
/// Each file is written beside its record and renamed over it, so a failure
/// anywhere in the write leaves the record it found rather than half a new
/// one. The staging name carries this process's id, because two
/// regenerations sharing one name would have one clobber the other's bytes
/// and the clean writer failing on a file the other had already moved.
#[test]
#[ignore = "writes the records; run deliberately"]
fn write_the_socket_records() {
    let built = contract();
    floors(&built).expect("the record is degraded, so writing it would pin the wrong shape");
    std::fs::create_dir_all(record_dir()).expect("create the record directory");
    for (name, body) in &built.records {
        let path = record_path(name);
        let staging = path.with_extension(format!("json.{}.new", std::process::id()));
        std::fs::write(&staging, body).expect("write the staged record");
        std::fs::rename(&staging, &path).expect("move the record into place");
        eprintln!("wrote {}", path.display());
    }
}
