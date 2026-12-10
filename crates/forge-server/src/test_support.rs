//! The records a log site emitted, for a test that has to read them back.
//!
//! A site's fields are its contract with whoever reads the log, and nothing
//! else in a test can see them: assertions about what a view drew say nothing
//! about what a failure was recorded as, or whether it was recorded at all.

use std::path::Path;
use std::sync::{Arc, Mutex};

/// The session ids the transcript fixtures are written under. The surface
/// verb and the transport's repair cache are tested against the same rows,
/// written where the CLI would have left them.
pub const SESSION_A: &str = "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45";
pub const SESSION_B: &str = "6c2d3e4f-5061-4b72-8839-ad1e2f3a4b56";
pub const SESSION_C: &str = "7d3e4f50-6172-4c83-9849-be2f3a4b5c67";
pub const SESSION_D: &str = "8e4f5061-7283-4d94-a95a-cf3a4b5c6d78";

/// Write `turns` user rows as the transcript of `session_id`, under the
/// project key `cwd` resolves to: where the CLI would have left them.
pub fn seed_transcript(projects: &Path, session_id: &str, turns: usize) {
    use std::fmt::Write as _;
    let mut body = String::new();
    for i in 0..turns {
        let _ = writeln!(
            body,
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"turn {i}\"}}}}"
        );
    }
    std::fs::write(projects.join(format!("{session_id}.jsonl")), body).expect("write");
}

/// Every record a site emitted while the capture was installed.
#[derive(Clone, Default)]
struct Caught(Arc<Mutex<Vec<(tracing::Level, String)>>>);

/// Every field the record carried, as `name=value`, so a test reads the
/// `event_name` and the seat off the site that emitted it.
#[derive(Default)]
struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if !self.0.is_empty() {
            self.0.push(' ');
        }
        let _ = std::fmt::write(&mut self.0, format_args!("{}={value:?}", field.name()));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Caught {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().expect("capture").push((*event.metadata().level(), fields.0));
    }
}

/// Everything `emit` logs while it runs, as (level, `name=value` fields).
pub fn logged(emit: impl FnOnce()) -> Vec<(tracing::Level, String)> {
    use tracing_subscriber::layer::SubscriberExt;

    let caught = Caught::default();
    let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
    let _guard = tracing::subscriber::set_default(subscriber);
    emit();
    caught.0.lock().expect("capture").clone()
}
