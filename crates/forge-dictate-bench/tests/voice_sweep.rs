//! The offline speaking-loop bench, headless.
//!
//! `#[ignore]`d because the full run needs the live speaking install, the
//! network and the candidate model's bytes in the bench cache.
//! `just voice-sweep-dry` prints the discovery report without downloading;
//! `just voice-sweep` benches every candidate not yet measured on the current
//! public corpus and writes `voice-results.json` under the bench cache.
//!
//! Nothing here writes the live store or the models directory: candidates
//! land in `<bench cache>/voice/`, the public corpus in
//! `<bench cache>/public-corpus`, and the results in
//! `<bench cache>/voice-results.json`.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;

use forge_dictate::bench::Tier;
use forge_dictate_bench::sweep::bench_cache_dir;
use forge_dictate_bench::voice::{self, VoiceResult};

/// `$CLAUDE_CONFIG_DIR`, else `~/.claude`: the config dir a running forge
/// boots from, which is where the roles' resolution lives.
fn config_dir() -> PathBuf {
    if let Ok(value) = std::env::var("CLAUDE_CONFIG_DIR") {
        let trimmed = value.trim_end_matches('/');
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::home_dir().expect("a home directory is required to locate the config dir").join(".claude")
}

fn app_support() -> PathBuf {
    forge_sdk::app_support_dir().expect("a data directory is required to locate forge's store")
}

fn print_table(rows: &[VoiceResult]) {
    if rows.is_empty() {
        println!("\nno speaking variant has been measured yet");
        return;
    }
    println!(
        "\n{:<18} {:>5} {:>6} {:>8} {:>10} {:>8} {:>12}  {:<20} corpus",
        "variant", "clips", "audio s", "WER", "first ms", "RTF", "peak rss", "measured at"
    );
    for row in rows {
        let variant = &row.variant;
        let clips = row.metrics.clips;
        let audio = row.corpus.audio_seconds;
        let wer = row.metrics.round_trip_wer;
        let first = row.metrics.first_audio_ms;
        let rtf = row.metrics.realtime_factor;
        let rss = row.metrics.peak_rss_bytes;
        let at = &row.at;
        let sha = row.corpus.sha256.as_str();
        let short = sha.get(..12).unwrap_or(sha);
        println!(
            "{variant:<18} {clips:>5} {audio:>6} {wer:>8.4} {first:>10} {rtf:>8.2} {rss:>12}  \
             {at:<20} {short}"
        );
    }
}

/// The discovery dry run: the live speaking variant, the candidates, whether
/// each is already measured on the current public corpus, and what a run
/// would fetch. Nothing is downloaded.
#[test]
#[ignore = "needs the bench store and the bundled corpus; run via just voice-sweep-dry"]
fn voice_sweep_discovery() {
    let report = voice::dry_report(&config_dir(), &app_support())
        .unwrap_or_else(|error| panic!("the voice sweep discovery report must build: {error}"));
    println!("{report}");
}

/// The full run: bench every candidate without a row on the current public
/// corpus, and save each result into `voice-results.json`.
#[test]
#[ignore = "needs the live speaking install, the network and the bench cache; run via just voice-sweep"]
fn voice_sweep() {
    let config = config_dir();
    let app = app_support();
    let cache = bench_cache_dir(&app);
    forge_dictate::bench::install_public_corpus(&cache).expect("the bundled public slice installs");
    let current = forge_dictate::bench::corpus(
        Tier::Public,
        &app.join("dictate-diagnostics"),
        &app.join("dictate-read-aloud"),
        &cache.join("public-corpus"),
    )
    .expect("the bundled public corpus reads")
    .id;

    println!("\n=== voice sweep (public corpus sha256 {}) ===", current.sha256);
    let mut held = voice::results(&cache).expect("the voice results read");
    let mut saved = false;
    let mut failures = Vec::new();
    for candidate in voice::candidates() {
        let variant = candidate.variant;
        let measured = held
            .rows
            .iter()
            .any(|row| row.variant == variant && row.corpus.sha256 == current.sha256);
        if measured {
            println!("{variant}: already measured on the current corpus");
            continue;
        }
        println!("{variant}: benching...");
        match voice::bench_variant(&config, &app, candidate) {
            Ok(result) => {
                voice::save_result(&cache, &result).expect("the voice result must write");
                saved = true;
                held = voice::results(&cache).expect("the voice results read");
                let metrics = &result.metrics;
                println!(
                    "{variant}: round_trip_wer {:.4}, first_audio_ms {}, realtime_factor {:.2}x",
                    metrics.round_trip_wer, metrics.first_audio_ms, metrics.realtime_factor
                );
            }
            Err(reason) => {
                println!("{variant}: not measured: {reason}");
                failures.push(format!("{variant}: {reason}"));
            }
        }
    }

    print_table(&held.rows);
    let path = voice::results_file(&cache);
    if saved {
        println!("\nwrote {}", path.display());
    } else {
        println!("\nnothing new was measured; {} was not written", path.display());
    }
    assert!(failures.is_empty(), "some candidates were not measured:\n{}", failures.join("\n"));
}
