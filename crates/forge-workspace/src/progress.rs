//! The runtime's progress stamp: the one signal the boot's stall watchdog
//! reads from outside the runtime.
//!
//! The stamp is an `AtomicU64` of milliseconds on a process-local
//! `Instant`. Only the periodic beat writes it - save the boot's one arming
//! beat before the watchdog starts - because a stamp moved from a work loop
//! would keep reporting progress for a runtime that can no longer run that
//! work. What a runtime path may record is the subject - the last command
//! dispatch was asked to run, and when - and the watchdog reads it with a
//! `try_lock`, so a thread that cannot take the lock still gets its report
//! out, only without a name.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::{Command, Workspace};

/// The last operation a runtime path named, and when it named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedOp {
    pub text: String,
    /// Milliseconds since the watch's epoch when the op was recorded.
    pub at_ms: u64,
}

/// How often the runtime beats. The watchdog's report is due one bound after
/// the last beat, so this is also the resolution of the elapsed it reports.
const PROGRESS_BEAT_INTERVAL: Duration = Duration::from_secs(1);

/// One sample of the stamp, as the watchdog reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressSample {
    /// Milliseconds since the watch's epoch at the last beat.
    pub stamp_ms: u64,
    /// The last operation a runtime path named, when it could be read
    /// without waiting.
    pub subject: Option<RecordedOp>,
}

/// The runtime's proof of life, shared between the beat and the watchdog.
pub struct ProgressWatch {
    epoch: Instant,
    stamp_ms: AtomicU64,
    subject: parking_lot::Mutex<Option<RecordedOp>>,
}

impl ProgressWatch {
    /// A watch whose clock starts now.
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            stamp_ms: AtomicU64::new(0),
            subject: parking_lot::Mutex::new(None),
        }
    }

    /// The watch's own clock, which every stamp is measured on.
    pub fn now_ms(&self) -> u64 {
        millis(self.epoch.elapsed())
    }

    /// Record one beat. The periodic task is the only caller, save the
    /// boot's one arming beat before the watchdog starts.
    pub fn beat(&self) {
        self.stamp_ms.store(self.now_ms(), Ordering::Release);
    }

    /// Name the operation a runtime path is entering or has just taken.
    /// The record carries when, so a report can say how stale the name is.
    pub fn record_op(&self, op: impl Into<String>) {
        *self.subject.lock() = Some(RecordedOp { text: op.into(), at_ms: self.now_ms() });
    }

    /// One sample for the watchdog: the stamp, and the last named op when
    /// the lock answers without waiting.
    pub fn sample(&self) -> ProgressSample {
        ProgressSample {
            stamp_ms: self.stamp_ms.load(Ordering::Acquire),
            // `try_lock` because the reader must never wait on a writer: a
            // sample without a subject is a report without a name, while a
            // reader parked on the lock is a report that never happens.
            subject: self.subject.try_lock().and_then(|subject| subject.clone()),
        }
    }
}

impl Default for ProgressWatch {
    fn default() -> Self {
        Self::new()
    }
}

/// A duration in whole milliseconds, saturating rather than wrapping.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// The subject a dispatch records: the seat when the command routes to one,
/// and the variant's name.
///
/// Built from the Debug impl's opening token rather than its whole output,
/// because some payloads are the session's own words - a hand-off's note, a
/// draft's feedback - and a WARN carries the subject into forge.log.
pub(crate) fn subject_for(command: &Command) -> String {
    let debug = format!("{command:?}");
    let variant = debug.split([' ', '{']).next().unwrap_or(debug.as_str());
    match command.key().or_else(|| carried_seat(command)) {
        Some(seat) => seat_op(seat, variant),
        None => variant.to_owned(),
    }
}

/// A subject built from a seat and an op name, in the one shape a sample
/// carries: `org/project/label: Op`.
pub(crate) fn seat_op(seat: &crate::SessionSlot, op: &str) -> String {
    format!("{}: {op}", seat.display())
}

/// The seat a command carries though `Command::key()` answers `None`: the
/// answer, delivery, dictation and review-thread variants route against
/// workspace state rather than a `SessionTask`'s, but each still names the
/// seat it is about.
///
/// **Exhaustive on purpose.** The match lists every command, so a new
/// variant cannot be added without deciding here whether it carries a seat
/// the report should name.
fn carried_seat(command: &Command) -> Option<&crate::SessionSlot> {
    match command {
        Command::RespondSlackPost { key, .. }
        | Command::RespondBrowserHandOff { key, .. }
        | Command::RespondTerminalHandOff { key, .. }
        | Command::AnswerDocumentHandOff { key, .. }
        | Command::RespondSettingsWrite { key, .. }
        | Command::RespondVaultAsk { key, .. }
        | Command::DictateStream { key, .. }
        | Command::DictateStop { key, .. } => Some(key),
        Command::DeliverPeerPrompt { caller, .. }
        | Command::DeliverThreadPrompt { caller, .. }
        | Command::DeliverThreadPromptToOrchestrator { caller, .. } => Some(caller),
        Command::SpawnThread { spawned_by, .. } => Some(spawned_by),
        Command::CloseSession { session_key } => Some(session_key),
        Command::SubmitReview { origin, .. } => Some(origin),
        Command::UpsertReviewThread { origin, .. } => origin.as_ref(),
        // Everything else routes by `Command::key()` or carries no seat.
        Command::Prompt { .. }
        | Command::PromptUnder { .. }
        | Command::Cancel { .. }
        | Command::CancelQueuedPrompt { .. }
        | Command::ReadCallOutput { .. }
        | Command::SetMode { .. }
        | Command::SetModel { .. }
        | Command::NewSession { .. }
        | Command::ResumeSession { .. }
        | Command::Handoff { .. }
        | Command::RespondPermission { .. }
        | Command::BiometricEnrol { .. }
        | Command::BiometricRewrite { .. }
        | Command::BiometricRelease { .. }
        | Command::BiometricRevoke { .. }
        | Command::VaultLock
        | Command::VaultEnrolmentMaterial { .. }
        | Command::VaultUnlock { .. }
        | Command::RespondQuestion { .. }
        | Command::SetDictateOverride { .. }
        | Command::ResetDictateOverrides { .. }
        | Command::DictateCatalogueCheck
        | Command::DictateInstall { .. }
        | Command::DictateActivate { .. }
        | Command::DictateDeactivate { .. }
        | Command::DictateBench { .. }
        | Command::DictateBenchStop
        | Command::VoiceBenchStart
        | Command::VoiceBenchStop
        | Command::DictateReadAloudStart { .. }
        | Command::DictateReadAloudStop { .. }
        | Command::DictateReadAloudDelete { .. }
        | Command::DictateBenchDelete { .. }
        | Command::DictateUninstall { .. }
        | Command::PluginInstall { .. }
        | Command::PluginUpdate { .. }
        | Command::PluginUpdateAll
        | Command::PluginCheckUpdates
        | Command::MarketplaceAdd { .. }
        | Command::MarketplaceRepair { .. }
        | Command::SpawnProject { .. }
        | Command::TaskVerdict { .. }
        | Command::TaskAnswer { .. }
        | Command::TaskAck { .. }
        | Command::TaskSnooze { .. }
        | Command::BoardSeen { .. }
        | Command::TaskRank { .. }
        | Command::TaskAssign { .. }
        | Command::TaskCreate { .. }
        | Command::TaskMove { .. }
        | Command::TaskReopen { .. }
        | Command::TaskReserve { .. }
        | Command::TaskRestore { .. }
        | Command::TaskDetail { .. }
        | Command::CloseThread { .. }
        | Command::DespawnThread { .. }
        | Command::DeliverGotifyMessage { .. }
        | Command::SetReviewThreadStatus { .. }
        | Command::DeleteReviewThread { .. }
        | Command::VoiceMode { .. }
        | Command::VoicePreview { .. }
        | Command::FileUploadBegin { .. }
        | Command::FileUploadResume { .. }
        | Command::FileUploadEnd { .. } => None,
    }
}

impl Workspace {
    /// The stamp the boot's stall watchdog samples.
    pub fn progress_watch(&self) -> Arc<ProgressWatch> {
        Arc::clone(&self.progress)
    }

    /// Start the periodic beat: one stamp per `PROGRESS_BEAT_INTERVAL`,
    /// from a subsystem member so a panic is restarted like the wave's other
    /// loops.
    pub fn start_progress_beat(self: &Arc<Self>) {
        self.start_progress_beat_with(PROGRESS_BEAT_INTERVAL);
    }

    pub(crate) fn start_progress_beat_with(self: &Arc<Self>, period: Duration) {
        let weak = Arc::downgrade(self);
        self.supervisor().spawn("progress_beat", forge_supervise::Policy::backoff(), move || {
            let weak = weak.clone();
            async move {
                // The first beat lands one period from the start, so a
                // restart cannot pin the stamp forward in a burst.
                let mut interval =
                    tokio::time::interval_at(tokio::time::Instant::now() + period, period);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let Some(workspace) = weak.upgrade() else {
                        return;
                    };
                    workspace.progress.beat();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::ProgressWatch;
    use crate::Command;
    use crate::SessionSlot;
    use std::time::Duration;

    /// The stamp is the beat's to move: a beat taken after a pause reads
    /// ahead of the value from before it, and never past the watch's own
    /// clock.
    #[test]
    fn a_beat_moves_the_stamp() {
        let watch = ProgressWatch::new();
        let before = watch.sample().stamp_ms;
        std::thread::sleep(Duration::from_millis(2));

        watch.beat();

        let after = watch.sample().stamp_ms;
        assert!(after > before, "a beat moves the stamp: {before} then {after}");
        assert!(after <= watch.now_ms(), "and never past the watch's clock: {after}");
    }

    /// The subject is the whole of what a stall names, so a recorded op has
    /// to be the one a sample carries.
    #[test]
    fn recording_an_op_names_the_subject() {
        let watch = ProgressWatch::new();
        assert_eq!(watch.sample().subject, None, "a new watch names nothing");
        // A beat and a pause put the stamp strictly below the window, so a
        // record that stored the stamp (or zero) instead of now cannot slip
        // through it.
        watch.beat();
        std::thread::sleep(Duration::from_millis(2));
        let before = watch.now_ms();
        assert!(
            before > watch.sample().stamp_ms,
            "the fixture keeps the stamp below the window: stamp {} not under {before}",
            watch.sample().stamp_ms,
        );

        watch.record_op("Busytools/forge/orchestrator: Cancel");

        let after = watch.now_ms();
        let recorded =
            watch.sample().subject.expect("the last recorded op is what a sample carries");
        assert_eq!(recorded.text, "Busytools/forge/orchestrator: Cancel");
        assert!(
            recorded.at_ms >= before && recorded.at_ms <= after,
            "the record carries when, so a report can age it: {} not in {before}..={after}",
            recorded.at_ms,
        );
    }

    /// **Every seat-carrying arm of the table names its seat.** One case per
    /// arm: the six answer variants are app-level by routing but still say
    /// which seat they are about, and the thread, close and review commands
    /// name the seat they act for or on.
    #[test]
    fn every_seat_carrying_command_names_its_seat() {
        let seat = || SessionSlot::new("Busytools", "forge", "orchestrator");
        let wrapped = crate::mcp::peers::types::WrappedPrompt {
            id: crate::mcp::peers::types::MessageId("m-1".to_owned()),
            kind: crate::mcp::peers::types::WrappedKind::Message,
            sender_name: "orchestrator".to_owned(),
            sender_org: "Busytools".to_owned(),
            body: "a message".to_owned(),
        };
        let id = uuid::Uuid::nil();
        let answer = forge_primitives::browser::HandOffAnswer {
            ending: forge_primitives::browser::HandOffEnding::Done,
            source: forge_primitives::browser::HandOffSource::default(),
            client: None,
        };
        let cases = vec![
            (
                "RespondSlackPost",
                Command::RespondSlackPost {
                    key: seat(),
                    id,
                    answer: forge_primitives::slack::SlackDraftAnswer::Approve,
                },
            ),
            ("RespondBrowserHandOff", Command::RespondBrowserHandOff { key: seat(), id, answer }),
            ("RespondTerminalHandOff", Command::RespondTerminalHandOff { key: seat(), id, answer }),
            (
                "AnswerDocumentHandOff",
                Command::AnswerDocumentHandOff {
                    key: seat(),
                    id,
                    answer: forge_primitives::document::DocumentHandOffEnding::NotNow,
                },
            ),
            (
                "RespondSettingsWrite",
                Command::RespondSettingsWrite { key: seat(), id, approved: false },
            ),
            (
                "RespondVaultAsk",
                Command::RespondVaultAsk {
                    key: seat(),
                    id,
                    answer: forge_primitives::vault::VaultAskAnswer {
                        decision: forge_primitives::vault::VaultAskDecision::Decline,
                        master_password: None,
                        two_factor: None,
                        released: None,
                    },
                },
            ),
            (
                "DeliverPeerPrompt",
                Command::DeliverPeerPrompt {
                    caller: seat(),
                    target_project: "forge".to_owned(),
                    wrapped: wrapped.clone(),
                    respond: None,
                },
            ),
            (
                "DeliverThreadPrompt",
                Command::DeliverThreadPrompt {
                    caller: seat(),
                    project_key: crate::ProjectKey::new("forge"),
                    target_label: "thread".to_owned(),
                    wrapped: wrapped.clone(),
                    respond: None,
                },
            ),
            (
                "DeliverThreadPromptToOrchestrator",
                Command::DeliverThreadPromptToOrchestrator {
                    caller: seat(),
                    // A distinct recipient, so naming the wrong field reds.
                    target_orchestrator_key: SessionSlot::new("Busytools", "forge", "someone-else"),
                    wrapped,
                    respond: None,
                },
            ),
            (
                "SpawnThread",
                Command::SpawnThread {
                    project_key: crate::ProjectKey::new("forge"),
                    label: "thread".to_owned(),
                    charter: "a charter".to_owned(),
                    spawned_by: seat(),
                    resume_existing: None,
                    kick: None,
                    resume_kick: None,
                    interactive: false,
                    mcp_families: None,
                    cwd: None,
                    engine: None,
                    from_boot_respawn: false,
                    return_to: None,
                },
            ),
            ("CloseSession", Command::CloseSession { session_key: seat() }),
            (
                "SubmitReview",
                Command::SubmitReview {
                    project: "forge".to_owned(),
                    branch: "main".to_owned(),
                    summary: None,
                    thread_ids: Vec::new(),
                    origin: seat(),
                    respond: None,
                },
            ),
            (
                "DictateStream",
                Command::DictateStream {
                    key: seat(),
                    options: crate::DictateAxes::default(),
                    surface: None,
                    initiator: None,
                },
            ),
            ("DictateStop", Command::DictateStop { key: seat(), submit: false, initiator: None }),
            (
                "UpsertReviewThread",
                Command::UpsertReviewThread {
                    project: "forge".to_owned(),
                    branch: "main".to_owned(),
                    thread: forge_primitives::review::ReviewThread {
                        id: "t-1".to_owned(),
                        anchor: forge_primitives::review::ReviewAnchor {
                            path: "src/main.rs".to_owned(),
                            side: forge_primitives::review::ReviewSide::New,
                            line: 1,
                            content_hash: 0,
                            context: Vec::new(),
                            base_ref: "main".to_owned(),
                        },
                        comments: Vec::new(),
                        status: forge_primitives::review::ReviewStatus::Open,
                        created_at: "2026-01-01T00:00:00Z".to_owned(),
                        updated_at: "2026-01-01T00:00:00Z".to_owned(),
                        commit: None,
                    },
                    origin: Some(seat()),
                    sent_words: None,
                    respond: None,
                },
            ),
        ];

        for (variant, command) in cases {
            assert_eq!(
                super::subject_for(&command),
                format!("{}: {variant}", seat().display()),
                "the subject names the seat and the op",
            );
        }
    }

    /// **A prompt held for a successor still records the op.** The delivery
    /// is parked before `route`, so that arm records its own line; deleting
    /// it leaves a held prompt as the last op the runtime never named.
    #[test]
    fn a_held_prompt_records_its_op() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let key = SessionSlot::new("Busytools", "forge", "orchestrator");
        let _handoff = workspace
            .open_replacement(&key, crate::handoff::WindowKind::Handoff)
            .expect("the seat is free");

        workspace
            .dispatch_workspace_prompt_under(
                &key,
                "a held delivery".to_owned(),
                crate::PromptSource::Forge,
                "uuid-2",
            )
            .expect("the prompt is held for the successor, not refused");

        let subject =
            workspace.progress_watch().sample().subject.expect("a held prompt names its op").text;
        assert!(
            subject.contains("Busytools/forge/orchestrator"),
            "the subject names the seat: {subject}"
        );
        assert!(subject.contains("PromptUnder"), "and the op: {subject}");
    }

    /// **The subject names the op and the seat, never the payload.** A
    /// draft's feedback is the session's own words, and the subject is
    /// carried into forge.log by the WARN.
    #[test]
    fn the_subject_names_the_op_without_its_payload() {
        let command = Command::RespondSlackPost {
            key: SessionSlot::new("Busytools", "forge", "orchestrator"),
            id: uuid::Uuid::nil(),
            answer: forge_primitives::slack::SlackDraftAnswer::SendBack {
                note: "the reader's own words".to_owned(),
            },
        };

        let subject = super::subject_for(&command);

        assert_eq!(
            subject, "Busytools/forge/orchestrator: RespondSlackPost",
            "an app-level answer still names the seat it is about",
        );
        assert!(!subject.contains("own words"), "the payload stays out of the log: {subject}");
        assert_eq!(
            super::subject_for(&Command::Cancel {
                key: SessionSlot::new("Busytools", "forge", "orchestrator")
            }),
            "Busytools/forge/orchestrator: Cancel",
            "a routed op names its seat",
        );
        assert_eq!(
            super::subject_for(&Command::DictateBenchStop),
            "DictateBenchStop",
            "an op that carries no seat at all is still named",
        );
    }

    /// The dispatch funnel is the site that knows the command and its seat,
    /// so it is the site that records them. A command for a seat with no
    /// session task is still an op dispatch was asked to run, which is
    /// exactly what a wedged runtime should leave behind.
    #[test]
    fn dispatch_records_the_command_it_was_asked_to_run() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let key = SessionSlot::new("Busytools", "forge", "orchestrator");

        let refused = workspace
            .dispatch(Command::Cancel { key })
            .expect_err("the stub has no session task for the seat");

        assert!(
            !refused.to_string().is_empty(),
            "the refusal is its own record; this test is about what dispatch wrote first",
        );
        let subject = workspace
            .progress_watch()
            .sample()
            .subject
            .expect("dispatch names the command it was asked to run")
            .text;
        assert!(
            subject.contains("Busytools/forge/orchestrator"),
            "the subject names the seat: {subject}"
        );
        assert!(subject.contains("Cancel"), "and the op: {subject}");
    }

    /// **A machinery delivery reaches the subject too.** Cron fires, peer
    /// prompts, Gotify and Slack deliveries route without crossing
    /// `dispatch`, and the row asks for the last op the runtime took
    /// whichever door it came through.
    #[test]
    fn a_machinery_delivery_records_its_op() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let key = SessionSlot::new("Busytools", "forge", "orchestrator");

        let refused = workspace
            .dispatch_workspace_prompt_under(
                &key,
                "a cron fire".to_owned(),
                crate::PromptSource::Forge,
                "uuid-1",
            )
            .expect_err("the stub has no session task for the seat");

        assert!(
            !refused.to_string().is_empty(),
            "the refusal is its own record; this test is about what the delivery wrote first",
        );
        let subject = workspace
            .progress_watch()
            .sample()
            .subject
            .expect("a delivery names the op it handed over")
            .text;
        assert!(
            subject.contains("Busytools/forge/orchestrator"),
            "the subject names the seat: {subject}"
        );
        assert!(subject.contains("PromptUnder"), "and the op: {subject}");
    }

    /// The beat runs on the runtime rather than being a stamp that only the
    /// constructor wrote: a started beat moves the stamp with no dispatch.
    #[tokio::test]
    async fn a_started_beat_moves_the_stamp() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let watch = workspace.progress_watch();
        let before = watch.sample().stamp_ms;

        workspace.start_progress_beat_with(Duration::from_millis(5));

        let moved = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if watch.sample().stamp_ms > before {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(moved.is_ok(), "the beat reaches the stamp without a dispatch");
    }
}
