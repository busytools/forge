//! A test-only tracing capture shared by the crate's unit tests.
//!
//! Records every event that carries an `event_name`, with its level and
//! rendered fields, so a test can assert the level of a warning and the
//! fields that make it actionable.

/// Every captured event: its level, the `event_name` it carries and the rest
/// of its fields rendered as `name=value`.
#[derive(Default, Clone)]
pub(crate) struct WarnedEvents(
    std::sync::Arc<std::sync::Mutex<Vec<(tracing::Level, String, String)>>>,
);

struct CollectEventName {
    name: String,
    fields: Vec<String>,
}

impl tracing::field::Visit for CollectEventName {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "event_name" {
            self.name = value.to_owned();
        } else {
            self.fields.push(format!("{}={}", field.name(), value));
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "event_name" {
            self.name = format!("{value:?}").trim_matches('"').to_owned();
        } else {
            self.fields.push(format!("{}={:?}", field.name(), value));
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WarnedEvents {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut visitor = CollectEventName { name: String::new(), fields: Vec::new() };
        event.record(&mut visitor);
        if !visitor.name.is_empty() {
            self.0.lock().expect("capture").push((
                *event.metadata().level(),
                visitor.name,
                visitor.fields.join(" "),
            ));
        }
    }
}

impl WarnedEvents {
    /// Every captured event, in order: level, event name and rendered fields.
    pub(crate) fn events(&self) -> Vec<(tracing::Level, String, String)> {
        self.0.lock().expect("capture").clone()
    }

    /// Whether `event` was logged, at WARN. **The level is half of the
    /// assertion**: a default directive that admits a target at `debug`
    /// still surfaces its WARN records, so the level is what tells which
    /// one was logged, and a target the default filters cap at `info` stops
    /// showing a demoted warn at all.
    pub(crate) fn warns(&self, event: &str) -> bool {
        self.0
            .lock()
            .expect("capture")
            .iter()
            .any(|(level, name, _)| name == event && *level == tracing::Level::WARN)
    }

    /// Every event name logged, in order.
    pub(crate) fn names(&self) -> Vec<String> {
        self.0.lock().expect("capture").iter().map(|(_, name, _)| name.clone()).collect()
    }

    /// The rendered fields of the last event carrying `name`.
    pub(crate) fn fields_for(&self, name: &str) -> Option<String> {
        self.0
            .lock()
            .expect("capture")
            .iter()
            .rev()
            .find(|(_, event, _)| event == name)
            .map(|(_, _, fields)| fields.clone())
    }
}
