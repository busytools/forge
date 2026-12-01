//! The runtime's progress stamp: the one signal the boot's stall watchdog
//! reads from outside the runtime.
//!
//! The stamp is an `AtomicU64` of milliseconds on a process-local
//! `Instant`. Only the periodic beat writes it, because a stamp moved from a
//! work loop would keep reporting progress for a runtime that can no longer
//! run that work. What a runtime path may record is the subject - the last
//! command dispatch was asked to run - and the watchdog reads it with a
//! `try_lock`, so a thread that cannot take the lock still gets its report
//! out, only without a name.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::{Command, Workspace};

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
    pub subject: Option<String>,
}

/// The runtime's proof of life, shared between the beat and the watchdog.
pub struct ProgressWatch {
    epoch: Instant,
    stamp_ms: AtomicU64,
    subject: parking_lot::Mutex<Option<String>>,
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

    /// Record one beat. The periodic task is the only caller.
    pub fn beat(&self) {
        self.stamp_ms.store(self.now_ms(), Ordering::Release);
    }

    /// Name the operation a runtime path is entering or has just taken.
    pub fn record_op(&self, op: impl Into<String>) {
        *self.subject.lock() = Some(op.into());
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
    match command.key() {
        Some(key) => format!("{}: {variant}", key.display()),
        None => variant.to_owned(),
    }
}

impl Workspace {
    /// The stamp the boot's stall watchdog samples.
    pub fn progress_watch(&self) -> Arc<ProgressWatch> {
        Arc::clone(&self.progress)
    }

    /// Start the periodic beat: one stamp per [`PROGRESS_BEAT_INTERVAL`],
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

        watch.record_op("Busytools/forge/lead: Cancel");

        assert_eq!(
            watch.sample().subject.as_deref(),
            Some("Busytools/forge/lead: Cancel"),
            "the last recorded op is what a sample carries",
        );
    }

    /// **The subject names the op and the seat, never the payload.** A
    /// draft's feedback is the session's own words, and the subject is
    /// carried into forge.log by the WARN.
    #[test]
    fn the_subject_names_the_op_without_its_payload() {
        let command = Command::RespondSlackPost {
            key: SessionSlot::new("Busytools", "forge", "lead"),
            id: uuid::Uuid::nil(),
            answer: forge_primitives::slack::SlackDraftAnswer::SendBack {
                note: "the reader's own words".to_owned(),
            },
        };

        let subject = super::subject_for(&command);

        assert_eq!(subject, "RespondSlackPost", "an app-level op is named without a seat");
        assert!(!subject.contains("own words"), "the payload stays out of the log: {subject}");
        assert_eq!(
            super::subject_for(&Command::Cancel {
                key: SessionSlot::new("Busytools", "forge", "lead")
            }),
            "Busytools/forge/lead: Cancel",
            "a routed op names its seat",
        );
    }

    /// The dispatch funnel is the site that knows the command and its seat,
    /// so it is the site that records them. A command for a seat with no
    /// session task is still an op dispatch was asked to run, which is
    /// exactly what a wedged runtime should leave behind.
    #[test]
    fn dispatch_records_the_command_it_was_asked_to_run() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let key = SessionSlot::new("Busytools", "forge", "lead");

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
            .expect("dispatch names the command it was asked to run");
        assert!(subject.contains("Busytools/forge/lead"), "the subject names the seat: {subject}");
        assert!(subject.contains("Cancel"), "and the op: {subject}");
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
