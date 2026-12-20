//! Wire-conformance harness for forge.
//!
//! `tests/socket_replay.rs` - the session socket's recorded contract. The
//! server's frames, updates and payload shapes are pinned against
//! `baselines/socket/<PROTOCOL_VERSION>/` and replay whenever this crate's
//! tests run (`just conformance`, `just check`);
//! `just conformance-record-socket` regenerates the record deliberately.
//!
//! [`engine_parity`] - the opt-in live differential matrix between `claude`
//! and the certified `claude-headless` port. Run with `just engine-parity`.

// This crate IS test infrastructure. `panic` / `expect` / `unwrap`
// are the right error-reporting paths for harness setup failures
// (missing records, unwritable files) - there's no recovery path beyond
// aborting the test run.
#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

pub mod engine_parity;
