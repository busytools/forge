//! Offline dictation tooling: live-role resolution, the weekly
//! exploration sweep, and the committed fixture bench. Dev-only, not in
//! the runtime path.
//!
//! [`live`] resolves the models the live dictate roles run on this
//! machine, off a copy of the store a running server holds, so a bench
//! outside forge measures what the boot would run. [`sweep`] is the
//! weekly exploration sweep: the feed's candidates, the budget, the
//! tested state, and the load smoke that stands between a download and a
//! bench.

// This crate IS test infrastructure. `panic` / `expect` / `unwrap` are
// the right error-reporting paths for bench setup failures (missing
// weights, a store that cannot be read): there is no recovery path
// beyond aborting the run.

pub mod live;
pub mod sweep;
