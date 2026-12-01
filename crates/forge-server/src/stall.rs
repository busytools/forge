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

use forge_workspace::progress::{ProgressSample, ProgressWatch};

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
    pub subject: Option<String>,
}

impl StallReport {
    /// Write the one WARN a due report is. This is forge's own health rather
    /// than a session's work, so the level is `warn` (rule 20), and the
    /// subject carries the seat when dispatch had recorded one.
    pub fn log(&self) {
        let subject = self.subject.as_deref().unwrap_or("<none>");
        tracing::warn!(
            target: "forge_server::stall",
            event_name = "server_stalled",
            elapsed_ms = u64::try_from(self.elapsed.as_millis()).unwrap_or(u64::MAX),
            bound_seconds = self.bound.as_secs(),
            subject = %subject,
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
        Some(StallReport { elapsed, bound: self.bound, subject: sample.subject.clone() })
    }
}

/// Start the process's stall watchdog against `watch`.
///
/// The thread ends when the watch does: the workspace it belongs to is gone,
/// and there is nothing left to report about.
pub fn spawn(watch: &Arc<ProgressWatch>) {
    // **Armed with a beat, not with the workspace's age.** The watch's clock
    // starts at construction, which is before the startup gate - a gate that
    // legitimately runs for minutes would otherwise read as a stall on the
    // first sample, before the periodic beat has had its first turn.
    watch.beat();
    tracing::debug!(
        target: "forge_server::stall",
        event_name = "stall_watchdog_started",
        bound_seconds = STALL_BOUND.as_secs(),
        sample_ms = SAMPLE_INTERVAL.as_millis(),
        "the runtime's stall watchdog is armed on its own thread",
    );
    if let Err(error) =
        spawn_with(Arc::downgrade(watch), SAMPLE_INTERVAL, STALL_BOUND, |report| report.log())
    {
        tracing::error!(
            target: "forge_server::stall",
            event_name = "stall_watchdog_spawn_failed",
            %error,
            consequence = "a stalled runtime has no in-process reporter this run",
            "the stall watchdog thread could not be started",
        );
    }
}

/// [`spawn`] with the cadence, the bound and the sink injected, so a test
/// drives the real thread against a real watch without waiting a minute.
pub fn spawn_with<E>(
    watch: Weak<ProgressWatch>,
    sample_interval: Duration,
    bound: Duration,
    emit: E,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    E: Fn(StallReport) + Send + 'static,
{
    std::thread::Builder::new().name("forge-stall-watchdog".to_owned()).spawn(move || {
        let mut detector = Detector::new(bound, bound);
        loop {
            std::thread::sleep(sample_interval);
            let Some(watch) = watch.upgrade() else {
                return;
            };
            let now_ms = watch.now_ms();
            let sample = watch.sample();
            drop(watch);
            if let Some(report) = detector.poll(now_ms, &sample) {
                emit(report);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{Detector, SAMPLE_INTERVAL, STALL_BOUND, spawn_with};
    use forge_workspace::progress::{ProgressSample, ProgressWatch};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    fn sample(stamp_ms: u64, subject: Option<&str>) -> ProgressSample {
        ProgressSample { stamp_ms, subject: subject.map(str::to_owned) }
    }

    /// **The shipped bounds are the documented pair.** The row is one WARN a
    /// minute for a stall, so both the threshold and the repeat sit on 60 s.
    #[test]
    fn the_shipping_bounds_are_the_documented_pair() {
        assert_eq!(STALL_BOUND, Duration::from_secs(60), "a stall is reported after a minute");
        assert_eq!(SAMPLE_INTERVAL, Duration::from_secs(1), "and sampled every second");
    }

    /// **A held stamp warns once per bound**, driven through the WARN the
    /// detector's report writes rather than through the report alone: the
    /// fields a reader greps are part of the contract.
    #[test]
    fn a_held_stamp_warns_once_per_bound() {
        let held = sample(0, Some("Busytools/forge/lead: PromptUnder"));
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
        for (fields, elapsed) in warnings.iter().zip([60_000_u64, 120_000, 180_000]) {
            assert!(
                fields.contains("event_name=\"server_stalled\""),
                "the record names the stall: {fields}",
            );
            assert!(fields.contains(&format!("elapsed_ms={elapsed}")), "and its elapsed: {fields}");
            assert!(fields.contains("bound_seconds=60"), "and the bound it crossed: {fields}");
            assert!(
                fields.contains("subject=Busytools/forge/lead: PromptUnder"),
                "and the last recorded subject: {fields}",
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

    /// **Arming beats the stamp.** The watch's clock starts at workspace
    /// construction, before the startup gate; without this beat a gate that
    /// ran for minutes would report as a stall before the periodic beat's
    /// first turn.
    #[test]
    fn arming_the_watchdog_beats_the_stamp() {
        let watch = Arc::new(ProgressWatch::new());
        let before = watch.sample().stamp_ms;
        std::thread::sleep(Duration::from_millis(2));

        super::spawn(&watch);

        assert!(watch.sample().stamp_ms > before, "the boot's arming is a beat of its own");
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

        drop(watch);
        handle.join().expect("the watchdog exits when the watch is gone");
    }
}
