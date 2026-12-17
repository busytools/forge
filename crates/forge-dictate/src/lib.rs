//! Local dictation: audio in, text out.
//!
//! The crate owns its model files, speech recognition and text
//! normalization, and knows nothing about the program embedding it.
//!
//! [`prepare`] fetches whatever models a [`Config`] names and checks
//! each one against its recorded size and SHA-256 before anything opens
//! it. A file whose size and modification time still match a digest
//! already verified against that same spec is not read again. A
//! truncated model does not fail at download time; it fails much
//! later, inside a model runtime, as an offset error that reads like a
//! bad build. Verifying first is what turns that into a sentence naming
//! the file.
//!
//! # Audio is 16 kHz mono
//!
//! A take is fed mono frames at 16 kHz; the device half - opening an
//! input, downmixing its channels, resampling - is `forge-capture`'s,
//! wherever a host opens it. Rate conversion is not implemented, so an
//! [`AudioSource`] declaring another rate is refused rather than
//! silently resampled. Adding it means a real filtered resampler
//! (`rubato`), because decimating without one folds everything above the
//! new Nyquist back into the speech band and yields confident wrong
//! words instead of obvious noise.
//!
//! # The model and engine API blocks
//!
//! The model and engine entry points are runtime-agnostic on purpose:
//! they block, and they must not be called from a runtime thread. An
//! async caller wraps each in `tokio::task::spawn_blocking` or its
//! equivalent. Calling one directly from an async context panics in a
//! debug build ("Cannot drop a runtime in a context where blocking is
//! not allowed") and, worse, succeeds in a release build having held a
//! runtime worker for the entire operation - so a release smoke test
//! passes while dev crashes.
//!
//! # The host-facing lifecycle is async
//!
//! [`host`] is the other surface: the take lifecycle and the preflight
//! are `async fn`s a host drives from its own runtime, and they run the
//! blocking engine work under `spawn_blocking` themselves. A host never
//! decides when to block; that split is inside this crate.

mod audio;
pub mod bench;
mod capture;
pub mod catalogue;
pub mod cleanup;
mod config;
mod diagnostics;
mod engine;
mod error;
mod fetch;
#[cfg(all(test, target_os = "macos"))]
mod gates;
pub mod host;
pub mod normalize;
mod repetition;
#[cfg(all(test, unix))]
mod staging;
#[cfg(test)]
mod staging_build_tie_test;
#[cfg(all(test, unix))]
mod staging_temp_test;
#[cfg(all(test, target_os = "macos"))]
mod staging_test;

pub use audio::{AudioSource, SAMPLE_RATE, Samples, resample_mono};
pub use config::{Config, ConfigBuilder, ModelFacts, ModelSpec, spec_for_download};
pub use engine::{
    Capture, CaptureMeter, Engine, FrameSink, Outcome, Stages, StreamCapture, Ticket, Transcript,
    WindowProgress,
};
pub use error::Error;
pub use fetch::{Progress, prepare};
pub use normalize::{NormalizeError, NormalizeOptions, Normalizer};
pub use transcribe_cpp::CancelToken;

#[cfg(test)]
mod tests_leaf_invariant {
    /// This crate is a leaf: it may depend on another LEAF forge crate and
    /// on nothing else of the workspace. It has two edges: `forge-capture`,
    /// which opens the microphone - the device half of a take, shared with
    /// a client's own shell - and `forge-primitives`, whose `SessionSlot`
    /// names the seat a take belongs to. Both are leaves.
    ///
    /// The primitives edge is deliberate and recorded in the project's
    /// `CLAUDE.md`: the leaf rule's intent is no workspace or server
    /// coupling, not no primitives. The host trait in [`host`] is what
    /// keeps the rest of the workspace out.
    ///
    /// Depending on the workspace's core is the change this guards: a
    /// host, a session or a view reaching into dictation would end the
    /// standalone primitive, and nothing catches it at compile time,
    /// because such an edge closes no cycle and the workspace builds fine.
    ///
    /// Asked of cargo's resolver rather than read out of the manifest,
    /// because a rename is exactly what a manifest hides and what the
    /// resolver has already undone. `--manifest-path` is a compile-time
    /// constant, so the answer does not depend on where this runs from.
    ///
    /// Checks direct dependencies only: a forge crate reached through a
    /// workspace crate not itself named `forge-*` is not caught.
    #[test]
    fn depends_on_no_forge_crate_but_a_leaf() {
        let output = std::process::Command::new(option_env!("CARGO").unwrap_or("cargo"))
            .args([
                "metadata",
                "--no-deps",
                "--offline",
                "--format-version",
                "1",
                "--manifest-path",
                concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
            ])
            .output()
            .expect("cargo metadata must run: a guard that cannot run is not a guard");
        assert!(
            output.status.success(),
            "cargo metadata failed, so the invariant is unchecked: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let metadata: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("cargo metadata emits json");
        let packages = metadata["packages"].as_array().into_iter().flatten();
        let forge_deps = |named: &str| -> Vec<String> {
            packages
                .clone()
                .find(|p| p["name"] == named)
                .unwrap_or_else(|| panic!("{named} must appear in its own metadata"))
                ["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|dep| dep["name"].as_str())
                .filter(|name| name.starts_with("forge-"))
                .map(str::to_owned)
                .collect()
        };

        let mine = forge_deps("forge-dictate");
        assert_eq!(
            mine,
            vec!["forge-capture".to_owned(), "forge-primitives".to_owned()],
            "forge-dictate's only forge-* dependencies are the capture and primitives leaves, \
             found {mine:?}"
        );
        for leaf in ["forge-capture", "forge-primitives"] {
            let theirs = forge_deps(leaf);
            assert!(
                theirs.is_empty(),
                "the crate forge-dictate leans on must itself be a leaf, but {leaf} depends on \
                 {theirs:?}"
            );
        }
    }
}
