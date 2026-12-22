//! The server's self-stall watchdog: a thread outside the runtime that
//! reports when the runtime stops proving it is scheduling.
//!
//! A tokio task cannot do this job. It is polled by the very worker pool it
//! would be watching, so a full-pool block takes the reporter down with the
//! thing it reports. The watchdog is a `std::thread` with its own OS thread
//! and its own wakeups, and tracing's non-blocking writer has a thread of
//! its own, so one WARN can land while every async worker is stuck.
//!
//! The stamp it samples is bumped by a periodic runtime task
//! (`progress_beat`), never by this thread: the question is whether the
//! runtime can still run a task at all, and only the runtime can answer it.

use std::sync::{Arc, Weak};
use std::time::Duration;

use forge_workspace::progress::{ProgressSample, ProgressWatch, RecordedOp};

/// A stall is reported once the stamp has not moved for this long, and the
/// report repeats on the same bound for as long as the stall lasts.
pub const STALL_BOUND: Duration = Duration::from_secs(60);

/// How often the watchdog samples the stamp. The elapsed a report names is
/// measured from the last beat, so this is the report's resolution.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// The one stall the detector has decided is due a WARN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StallReport {
    /// How long the stamp has stood still.
    pub elapsed: Duration,
    /// The bound the elapsed crossed, so the line states its own threshold.
    pub bound: Duration,
    /// The last operation a runtime path named, when it named one.
    pub subject: Option<RecordedOp>,
    /// How old that name was when the report was due: a wedge unrelated to
    /// the last dispatch would otherwise read as if that op was in flight.
    pub subject_age: Option<Duration>,
}

impl StallReport {
    /// Write the one WARN a due report is. This is forge's own health rather
    /// than a session's work, so the level is `warn` (rule 20), and the
    /// subject carries the seat when dispatch had recorded one.
    pub fn log(self) {
        let subject = self.subject.as_ref().map_or("<none>", |record| record.text.as_str());
        let subject_age =
            self.subject_age.map_or_else(|| "<none>".to_owned(), |age| age.as_millis().to_string());
        tracing::warn!(
            target: "forge_server::stall",
            event_name = "server_stalled",
            elapsed_ms = u64::try_from(self.elapsed.as_millis()).unwrap_or(u64::MAX),
            bound_seconds = self.bound.as_secs(),
            subject = %subject,
            subject_age_ms = %subject_age,
            "the runtime has made no progress past its bound; the watchdog runs outside it, \
             so the server is stalled rather than crashed",
        );
    }
}

/// The last report, so a stall that keeps holding repeats on its bound
/// instead of on every sample.
#[derive(Debug, Clone, Copy)]
struct LastReport {
    /// The stamp the report was about. A moved stamp starts a new episode.
    stamp_ms: u64,
    /// The clock the report was written at.
    at_ms: u64,
}

/// The detector, a pure function of the clock and the sample.
pub struct Detector {
    bound: Duration,
    repeat: Duration,
    last_report: Option<LastReport>,
}

impl Detector {
    pub fn new(bound: Duration, repeat: Duration) -> Self {
        Self { bound, repeat, last_report: None }
    }

    /// Feed one sample taken at `now_ms`; answer the report a WARN is due
    /// for, if one is.
    ///
    /// A stamp that is younger than the bound clears the episode, so a
    /// stall that ends and later starts again waits a full bound for its
    /// first report rather than one repeat.
    pub fn poll(&mut self, now_ms: u64, sample: &ProgressSample) -> Option<StallReport> {
        let elapsed = Duration::from_millis(now_ms.saturating_sub(sample.stamp_ms));
        if elapsed < self.bound {
            // A stamp inside the bound is the runtime alive, so whatever
            // episode was open is over.
            self.last_report = None;
            return None;
        }
        if let Some(last) = self.last_report
            && last.stamp_ms == sample.stamp_ms
            && Duration::from_millis(now_ms.saturating_sub(last.at_ms)) < self.repeat
        {
            return None;
        }
        self.last_report = Some(LastReport { stamp_ms: sample.stamp_ms, at_ms: now_ms });
        Some(StallReport {
            elapsed,
            bound: self.bound,
            subject: sample.subject.clone(),
            subject_age: sample
                .subject
                .as_ref()
                .map(|record| Duration::from_millis(now_ms.saturating_sub(record.at_ms))),
        })
    }
}

/// Start the process's stall watchdog against `watch`.
///
/// The thread ends when the watch does: the workspace it belongs to is gone,
/// and there is nothing left to report about.
pub fn spawn(watch: &Arc<ProgressWatch>) -> std::io::Result<std::thread::JoinHandle<()>> {
    // **Armed with a beat, not with the workspace's age.** The watch's clock
    // starts at construction, which is before the startup gate - a gate that
    // legitimately runs for minutes would otherwise read as a stall on the
    // first sample, before the periodic beat has had its first turn.
    watch.beat();
    match spawn_with(
        Arc::downgrade(watch),
        SAMPLE_INTERVAL,
        STALL_BOUND,
        STALL_BOUND,
        StallReport::log,
    ) {
        Ok(handle) => {
            // **Only a thread that really started says so.** The line is a
            // reader's proof the instrument is armed, so it follows the
            // spawn rather than announcing an attempt - and it takes its
            // thread name from the handle, which makes a line emitted before
            // the spawn a compile error rather than a lie.
            tracing::debug!(
                target: "forge_server::stall",
                event_name = "stall_watchdog_started",
                bound_seconds = STALL_BOUND.as_secs(),
                sample_ms = SAMPLE_INTERVAL.as_millis(),
                repeat_seconds = STALL_BOUND.as_secs(),
                thread = %handle.thread().name().unwrap_or("<unnamed>"),
                "the runtime's stall watchdog is armed on its own thread",
            );
            Ok(handle)
        }
        Err(error) => {
            tracing::error!(
                target: "forge_server::stall",
                event_name = "stall_watchdog_spawn_failed",
                %error,
                consequence = "a stalled runtime has no in-process reporter this run",
                "the stall watchdog thread could not be started",
            );
            Err(error)
        }
    }
}

/// The ERROR a report's own sink panic leaves: the report was lost, and the
/// line says what it carried so the stall is not silent about it.
fn log_emit_panic(elapsed: Duration, subject: Option<&str>) {
    tracing::error!(
        target: "forge_server::stall",
        event_name = "stall_watchdog_emit_panicked",
        elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        subject = %subject.unwrap_or("<none>"),
        consequence = "this report was lost; the reporter keeps sampling",
        "the watchdog's own report panicked",
    );
}

/// [`spawn`] with the cadence, the bound, the repeat and the sink injected,
/// so a test drives the real thread against a real watch without waiting a
/// minute.
pub fn spawn_with<E>(
    watch: Weak<ProgressWatch>,
    sample_interval: Duration,
    bound: Duration,
    repeat: Duration,
    emit: E,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    E: Fn(StallReport) + Send + 'static,
{
    std::thread::Builder::new().name("forge-stall-watchdog".to_owned()).spawn(move || {
        let mut detector = Detector::new(bound, repeat);
        loop {
            std::thread::sleep(sample_interval);
            let Some(watch) = watch.upgrade() else {
                return;
            };
            let now_ms = watch.now_ms();
            let sample = watch.sample();
            drop(watch);
            if let Some(report) = detector.poll(now_ms, &sample) {
                // **A bad sink must not kill the reporter.** This thread is
                // the only thing that can report a stalled runtime, so one
                // panicking emit is recorded and the loop keeps sampling; the
                // next repeat tries again.
                let lost_elapsed = report.elapsed;
                let lost_subject = report.subject.as_ref().map(|op| op.text.clone());
                let emitted =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| emit(report)));
                if emitted.is_err() {
                    log_emit_panic(lost_elapsed, lost_subject.as_deref());
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{Detector, SAMPLE_INTERVAL, STALL_BOUND, spawn, spawn_with};
    use forge_workspace::progress::{ProgressSample, ProgressWatch, RecordedOp};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    fn sample(stamp_ms: u64, subject: Option<(&str, u64)>) -> ProgressSample {
        ProgressSample {
            stamp_ms,
            subject: subject.map(|(text, at_ms)| RecordedOp { text: text.to_owned(), at_ms }),
        }
    }

    /// **The shipped bounds keep the detector resolvable and alive.** A zero
    /// sample interval spins the watchdog, and a bound inside one sample
    /// interval reports a stall the detector cannot resolve.
    #[test]
    fn the_shipped_bounds_keep_the_detector_resolvable() {
        assert!(
            SAMPLE_INTERVAL > Duration::ZERO,
            "the watchdog samples the stamp on a positive interval",
        );
        assert!(
            STALL_BOUND > SAMPLE_INTERVAL,
            "the stall bound is coarser than the sample interval that resolves its onset",
        );
    }

    /// **A held stamp warns once per bound**, driven through the WARN the
    /// detector's report writes rather than through the report alone: the
    /// fields a reader greps are part of the contract.
    #[test]
    fn a_held_stamp_warns_once_per_bound() {
        let held = sample(0, Some(("Busytools/forge/orchestrator: PromptUnder", 30_000)));
        let mut detector = Detector::new(STALL_BOUND, STALL_BOUND);

        let caught = crate::test_support::logged(|| {
            for at in [0_u64, 59_999, 60_000, 61_000, 119_999, 120_000, 180_000] {
                if let Some(report) = detector.poll(at, &held) {
                    report.log();
                }
            }
        });
        let warnings: Vec<&String> = caught
            .iter()
            .filter_map(|(level, fields)| (*level == tracing::Level::WARN).then_some(fields))
            .collect();

        assert_eq!(warnings.len(), 3, "one WARN at 60 s, 120 s and 180 s: {caught:?}");
        // The op was recorded 30 s into the watch, so each report ages it by
        // the time that has passed since then - not by the time it stood
        // still, which a fixture tying `at_ms` to the stamp could not tell
        // apart.
        for (fields, (elapsed, age)) in
            warnings.iter().zip([(60_000_u64, 30_000_u64), (120_000, 90_000), (180_000, 150_000)])
        {
            assert!(
                fields.contains("event_name=\"server_stalled\""),
                "the record names the stall: {fields}",
            );
            assert!(fields.contains(&format!("elapsed_ms={elapsed}")), "and its elapsed: {fields}");
            assert!(fields.contains("bound_seconds=60"), "and the bound it crossed: {fields}");
            assert!(
                fields.contains("subject=Busytools/forge/orchestrator: PromptUnder"),
                "and the last recorded subject: {fields}",
            );
            assert!(
                fields.contains(&format!("subject_age_ms={age}")),
                "and how stale that name was when the report was due: {fields}",
            );
        }
    }

    /// **A moving stamp stays silent.** The runtime proving it is scheduling
    /// is the whole of the negative case.
    #[test]
    fn a_moving_stamp_stays_silent() {
        let mut detector = Detector::new(STALL_BOUND, STALL_BOUND);

        let caught = crate::test_support::logged(|| {
            for at in (0_u64..=300_000).step_by(1_000) {
                // A beat 100 ms before every sample: the stamp never stands
                // still for the bound.
                let moving = sample(at.saturating_sub(100), None);
                if let Some(report) = detector.poll(at, &moving) {
                    report.log();
                }
            }
        });

        assert!(caught.is_empty(), "a beating runtime warns nothing: {caught:?}");
    }

    /// **A report with no recorded subject renders both fields as `<none>`.**
    /// The two are a reader's whole answer to "what was it doing", so an
    /// empty subject must read as absent rather than as a blank name or a
    /// fresh age.
    #[test]
    fn a_report_with_no_subject_renders_none() {
        let mut detector = Detector::new(STALL_BOUND, STALL_BOUND);
        let report = detector.poll(60_000, &sample(0, None)).expect("a minute held is due");

        let caught = crate::test_support::logged(|| report.log());

        let fields = caught
            .iter()
            .find(|(level, _)| *level == tracing::Level::WARN)
            .map(|(_, fields)| fields)
            .expect("the report is one WARN");
        assert!(fields.contains("subject=<none>"), "an absent subject reads as absent: {fields}");
        assert!(fields.contains("subject_age_ms=<none>"), "and so does its age: {fields}");
    }

    /// **The first report names the elapsed it crossed**, not the sample
    /// interval and not the time since it last spoke.
    #[test]
    fn the_first_report_names_the_bound_that_elapsed() {
        let held = sample(1_000, None);
        let mut detector = Detector::new(STALL_BOUND, STALL_BOUND);

        assert_eq!(detector.poll(60_999, &held), None, "one millisecond short is silent");
        let report = detector.poll(61_000, &held).expect("a minute held is due");

        assert_eq!(report.elapsed, STALL_BOUND, "the elapsed is the holding time");
        assert_eq!(report.bound, STALL_BOUND);
        assert_eq!(report.subject, None, "nothing was recorded, so nothing is claimed");
        assert_eq!(report.subject_age, None, "and nothing is aged");
    }

    /// **A stall that ends starts over.** After a report and a fresh beat,
    /// the next report waits a full bound from that beat rather than one
    /// repeat from the old one.
    #[test]
    fn a_recovered_stall_starts_over() {
        let mut detector = Detector::new(STALL_BOUND, STALL_BOUND);
        assert!(detector.poll(60_000, &sample(0, None)).is_some(), "the first episode reports");

        assert_eq!(
            detector.poll(61_000, &sample(61_000, None)),
            None,
            "a fresh stamp clears the episode",
        );
        assert_eq!(
            detector.poll(120_999, &sample(61_000, None)),
            None,
            "the next report waits a full bound from the new stamp, not one repeat",
        );
        let report =
            detector.poll(121_000, &sample(61_000, None)).expect("one bound after the fresh beat");
        assert_eq!(report.elapsed, STALL_BOUND);
    }

    /// **The composition is pinned**: `spawn` starts a thread, beats the
    /// stamp once, and says so only once the thread exists. The assertions
    /// read the line's literals back and its thread name, which comes from
    /// the handle, so a line emitted before the spawn would not compile.
    /// What `spawn` passes to `spawn_with` is not observed here: the line
    /// and the call are fed from the same constants by construction.
    /// Dropping the `spawn_with` call leaves no handle to join.
    #[test]
    fn spawn_arms_the_watch_and_reports_the_shipped_bounds() {
        let watch = Arc::new(ProgressWatch::new());
        let before = watch.sample().stamp_ms;
        std::thread::sleep(Duration::from_millis(2));

        let mut started = None;
        let caught = crate::test_support::logged(|| {
            started = Some(spawn(&watch).expect("the watchdog thread starts"));
        });

        assert!(watch.sample().stamp_ms > before, "the boot's arming is a beat of its own");
        let fields = caught
            .iter()
            .find(|(level, fields)| {
                *level == tracing::Level::DEBUG
                    && fields.contains("event_name=\"stall_watchdog_started\"")
            })
            .map(|(_, fields)| fields)
            .expect("a started thread says so");
        assert!(
            fields.contains(&format!("bound_seconds={}", STALL_BOUND.as_secs())),
            "the line names the shipped bound: {fields}",
        );
        assert!(
            fields.contains(&format!("sample_ms={}", SAMPLE_INTERVAL.as_millis())),
            "and the shipped cadence: {fields}",
        );
        assert!(
            fields.contains(&format!("repeat_seconds={}", STALL_BOUND.as_secs())),
            "and the repeat the line states: {fields}",
        );
        assert!(
            fields.contains("thread=forge-stall-watchdog"),
            "and the thread it names, taken from the handle: {fields}",
        );

        // **The handle is a real thread, and it ends with the watch.** Without
        // that, a test could not tell a started watchdog from a dropped call.
        drop(watch);
        started
            .expect("the handle was captured")
            .join()
            .expect("the watchdog exits with the watch");
    }

    /// **The real thread reports a silent runtime and stays quiet for a
    /// beaten one.** Both arms through one watchdog, so the thread's own
    /// wiring is what is measured; the clock-driven cases above pin the
    /// cadence.
    ///
    /// **The margins are for a loaded runner.** The property is ordering,
    /// not millisecond precision: a 5 ms beat against a 2 s bound means a
    /// runner has to starve the beater for two whole seconds before the
    /// silence arm can be a false positive. A tight pair (a 10 ms beat
    /// against a 500 ms bound) fails on a busy box while the watchdog is
    /// correct, which is the flake this shape removes.
    #[test]
    fn the_watchdog_thread_reports_a_silent_watch_and_ignores_a_beaten_one() {
        let watch = Arc::new(ProgressWatch::new());
        let (tx, rx) = mpsc::channel();
        let handle = spawn_with(
            Arc::downgrade(&watch),
            Duration::from_millis(25),
            Duration::from_secs(2),
            Duration::from_secs(2),
            move |report| {
                let _ = tx.send(report);
            },
        )
        .expect("the watchdog thread starts");

        // A beat every 5 ms from a thread of its own: the watchdog must stay
        // quiet for the window.
        let stop = Arc::new(AtomicBool::new(false));
        let beater = {
            let watch = Arc::clone(&watch);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    watch.beat();
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        std::thread::sleep(Duration::from_millis(1_000));
        assert!(rx.try_recv().is_err(), "a beaten watch is not reported as stalled");
        stop.store(true, Ordering::Relaxed);
        beater.join().expect("the beater stops");

        // With the beat stopped the same watchdog must speak, which proves
        // the silence above was the stamp moving rather than a dead thread.
        let report = rx.recv_timeout(Duration::from_secs(5)).expect("a silent watch reports");
        assert!(report.elapsed >= Duration::from_secs(2), "elapsed: {:?}", report.elapsed);

        // **And it repeats on the bound, not on the sample.** One second
        // after the first report there must be nothing, and the second must
        // arrive within the following repeat window. A `spawn_with` that
        // passed a zero repeat would speak again immediately and redden the
        // first half.
        assert!(
            rx.recv_timeout(Duration::from_secs(1)).is_err(),
            "a repeat is due one bound after the report, not one sample",
        );
        let second = rx.recv_timeout(Duration::from_secs(3)).expect("the stall repeats");
        assert!(second.elapsed >= Duration::from_secs(3), "elapsed: {:?}", second.elapsed);

        drop(watch);
        handle.join().expect("the watchdog exits when the watch is gone");
    }

    /// **A panicking sink does not kill the reporter.** The watchdog thread
    /// is the only thing that can report a stalled runtime, so one bad emit
    /// is recorded and the loop keeps sampling; the next repeat must arrive.
    #[test]
    fn a_panicking_sink_does_not_kill_the_reporter() {
        let watch = Arc::new(ProgressWatch::new());
        let (tx, rx) = mpsc::channel();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let handle = spawn_with(
            Arc::downgrade(&watch),
            Duration::from_millis(5),
            Duration::from_millis(50),
            Duration::from_millis(50),
            move |report| {
                assert!(
                    counter.fetch_add(1, Ordering::SeqCst) != 0,
                    "a sink that gives up on its first report",
                );
                let _ = tx.send(report);
            },
        )
        .expect("the watchdog thread starts");

        let report =
            rx.recv_timeout(Duration::from_secs(5)).expect("the reporter survives the panic");

        assert!(report.elapsed >= Duration::from_millis(50), "the repeat still reports a stall");
        assert!(calls.load(Ordering::SeqCst) >= 2, "the loop sampled again after the panic");
        drop(watch);
        handle.join().expect("the watchdog exits when the watch is gone");
    }

    /// **The lost report is named.** A sink that panicked took one report
    /// with it, so the ERROR says which stall it was and what it carried -
    /// the elapsed and the subject - or the lost report is the silence the
    /// watchdog exists to break.
    #[test]
    fn the_lost_report_is_named_when_an_emit_panics() {
        let caught = crate::test_support::logged(|| {
            super::log_emit_panic(
                Duration::from_secs(61),
                Some("Busytools/forge/orchestrator: PromptUnder"),
            );
        });

        let fields = caught
            .iter()
            .find(|(level, _)| *level == tracing::Level::ERROR)
            .map(|(_, fields)| fields)
            .expect("the panic is one ERROR");
        assert!(
            fields.contains("event_name=\"stall_watchdog_emit_panicked\""),
            "the record names the lost emit: {fields}",
        );
        assert!(fields.contains("elapsed_ms=61000"), "and the stall it carried: {fields}");
        assert!(
            fields.contains("subject=Busytools/forge/orchestrator: PromptUnder"),
            "and the subject: {fields}",
        );
        assert!(
            fields.contains("consequence=\"this report was lost; the reporter keeps sampling\""),
            "and what a reader should expect next: {fields}",
        );
    }

    /// **The watchdog reports while the runtime's worker is blocked.** The
    /// one body claim with only a type-level guard is that the reporter is
    /// not a tokio task; a current-thread runtime whose only worker sleeps
    /// past the bound can poll nothing, so a flag the emit closure sets is
    /// proof the report came from the watchdog's own OS thread.
    #[tokio::test(flavor = "current_thread")]
    async fn the_watchdog_reports_while_the_runtime_worker_is_blocked() {
        let watch = Arc::new(ProgressWatch::new());
        let reported = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&reported);
        let handle = spawn_with(
            Arc::downgrade(&watch),
            Duration::from_millis(10),
            Duration::from_millis(200),
            Duration::from_millis(200),
            move |_| flag.store(true, Ordering::SeqCst),
        )
        .expect("the watchdog thread starts");

        // The current thread is this runtime's only worker. Sleeping it is a
        // runtime that cannot poll a task at all, for three times the bound:
        // the case is ordering, and a loaded runner must not turn it into a
        // race.
        std::thread::sleep(Duration::from_millis(600));

        assert!(
            reported.load(Ordering::SeqCst),
            "the report lands while the runtime cannot poll a task",
        );
        drop(watch);
        handle.join().expect("the watchdog exits when the watch is gone");
    }
}
