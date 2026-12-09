//! The host's local IANA timezone, resolved dynamically, and time
//! spans between RFC-3339 instants. A generic OS-env probe shared by
//! the usage scan's day-bucketing, the SCHEDULES schedule formatter
//! and the turn rows a view draws from a transcript.

use time::format_description::well_known::Rfc3339;
use time_tz::{Tz, timezones};

/// The OS-configured IANA timezone, read dynamically. Uses
/// `iana-time-zone` (multithread-safe on Unix, unlike
/// `time::UtcOffset::current_local_offset`, which errors in a threaded
/// process). Falls back to UTC with a warn only when the zone can't be
/// resolved - the rare exception, so "today" tracks the user's wall clock.
pub fn system_timezone() -> &'static Tz {
    match iana_time_zone::get_timezone() {
        Ok(name) => timezones::get_by_name(&name).unwrap_or_else(|| {
            tracing::warn!(
                target: "forge_agent::env::timezone",
                %name,
                "unknown system timezone; falling back to UTC",
            );
            timezones::db::UTC
        }),
        Err(error) => {
            tracing::warn!(
                target: "forge_agent::env::timezone",
                %error,
                "system timezone unavailable; falling back to UTC",
            );
            timezones::db::UTC
        }
    }
}

/// The milliseconds from one RFC-3339 instant the CLI wrote to another.
/// `None` unless both parse and the second is not earlier than the first.
pub fn millis_between(from: &str, to: &str) -> Option<u64> {
    let from = time::OffsetDateTime::parse(from, &Rfc3339).ok()?;
    let to = time::OffsetDateTime::parse(to, &Rfc3339).ok()?;
    u64::try_from((to - from).whole_milliseconds()).ok()
}

#[cfg(test)]
mod tests {
    use super::millis_between;

    /// The span between two of a turn's own rows. A pair the wrong way round
    /// has no span: zero and a wrapped count both read as a measurement.
    #[test]
    fn a_span_is_the_time_between_two_rows_and_nothing_when_it_runs_backwards() {
        assert_eq!(
            millis_between("2026-04-22T04:15:27.000Z", "2026-04-22T04:18:08.000Z"),
            Some(161_000),
            "two minutes and forty-one seconds",
        );
        assert_eq!(
            millis_between("2026-04-22T04:18:08.000Z", "2026-04-22T04:15:27.000Z"),
            None,
            "a span that runs backwards is not a duration",
        );
        assert_eq!(
            millis_between("2026-04-22T04:15:27.000Z", "nonsense"),
            None,
            "and neither is a pair with an unreadable end"
        );
    }
}
