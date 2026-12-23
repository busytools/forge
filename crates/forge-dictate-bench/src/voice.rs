//! The offline speaking-loop bench: the Kokoro ONNX variants the engine
//! loads, scored over the bundled public corpus against the live dictation
//! pair.
//!
//! **One candidate at a time, into the bench cache.** A candidate's model
//! file lands under `<bench cache>/voice/<file>`, checked against the
//! release's declared sha256, and the voices come from the live speaking
//! install's record; the public corpus is installed and read under the bench
//! cache. Nothing here writes the live store or the models directory.
//!
//! **Results are keyed by `(variant, corpus.sha256)`.** A later run replaces
//! the row it repeats, so a candidate already measured on the current corpus
//! is kept and not re-run, and `voice-results.json` holds one row per
//! candidate and corpus, newest first.

use std::cmp::Ordering;
use std::io::{Read as _, Write as _};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use forge_dictate::bench::{CorpusId, Tier};
use forge_tts::bench::{BenchClip, TtsBenchResult};
use forge_workspace::install::tts_settings;
use forge_workspace::tts::{SpeakingFrom, SpeakingInstall, SpeakingVariant, VARIANTS};
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::live::{LiveSnapshot, resolved_live, speaking_installs};
use crate::sweep::{bench_cache_dir, safe_file_name};

/// The voice results file under the bench cache.
const VOICE_RESULTS_FILE: &str = "voice-results.json";

/// The lock file beside the results, serialising a read-merge-write so two
/// overlapping sweeps never discard each other's row.
const VOICE_RESULTS_LOCK: &str = "voice-results.lock";

/// The directory candidate model files are cached in, under the bench cache.
const VOICE_CACHE_DIR: &str = "voice";

/// One measured speaking variant on one corpus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceResult {
    pub variant: String,
    pub metrics: TtsBenchResult,
    pub corpus: CorpusId,
    /// RFC 3339.
    pub at: String,
}

/// The results file as it holds them: one row per `(variant, corpus.sha256)`,
/// newest first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VoiceResults {
    pub rows: Vec<VoiceResult>,
}

/// The speaking variant the boot runs on this machine and its install
/// record.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveSpeaking {
    pub variant: SpeakingVariant,
    /// Where the variant came from: `[tts] speaking_model` or the compiled
    /// pin.
    pub source: SpeakingFrom,
    /// Whether `[tts] enabled` is on; the sweep refuses when it is off.
    pub enabled: bool,
    pub install: Option<SpeakingInstall>,
}

/// The speaking variants the bench evaluates: the engine's own three.
pub fn candidates() -> &'static [SpeakingVariant] {
    VARIANTS
}

/// Resolve the speaking variant the boot runs on this machine, and its
/// install record, read off a store copy.
pub fn live_speaking(config_dir: &Path, app_support: &Path) -> Result<LiveSpeaking, String> {
    let settings = tts_settings(config_dir)?;
    let (variant, source) = match settings.configured_variant()? {
        Some(variant) => (variant, SpeakingFrom::Config),
        None => (SpeakingVariant::pinned(), SpeakingFrom::Pin),
    };
    let install = speaking_installs(config_dir, app_support)?
        .into_iter()
        .find(|record| record.variant == variant.variant);
    Ok(LiveSpeaking { variant, source, enabled: settings.enabled, install })
}

/// How the dry report spells where the live variant came from.
fn source_label(source: &SpeakingFrom) -> &'static str {
    match source {
        SpeakingFrom::Config => "config",
        SpeakingFrom::Pin => "pin",
    }
}

/// Where the speaking results file lives under the bench cache.
pub fn results_file(cache: &Path) -> PathBuf {
    cache.join(VOICE_RESULTS_FILE)
}

/// Read the results file under `cache`. A missing file is an empty set: a
/// first run has nothing measured yet.
pub fn results(cache: &Path) -> Result<VoiceResults, String> {
    let path = results_file(cache);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(VoiceResults::default());
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let mut held: VoiceResults =
        serde_json::from_str(&raw).map_err(|error| format!("{}: {error}", path.display()))?;
    sort_newest_first(&mut held.rows);
    Ok(held)
}

/// Merge one result into the results file under `cache`: a row for the same
/// `(variant, corpus.sha256)` is replaced, and the rows stay newest first.
///
/// The whole read-merge-write runs under an exclusive lock on the sibling
/// `voice-results.lock`, so two overlapping runs each merge over the rows
/// the other landed rather than overwriting them.
pub fn save_result(cache: &Path, result: &VoiceResult) -> Result<(), String> {
    std::fs::create_dir_all(cache).map_err(|error| format!("{}: {error}", cache.display()))?;
    let lock_path = cache.join(VOICE_RESULTS_LOCK);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|error| format!("{}: {error}", lock_path.display()))?;
    flock(&lock, FlockOperation::LockExclusive)
        .map_err(|error| format!("{}: {error}", lock_path.display()))?;
    let outcome = merge_result(cache, result);
    let released = flock(&lock, FlockOperation::Unlock)
        .map_err(|error| format!("{}: {error}", lock_path.display()));
    outcome.and(released)
}

/// The read-merge-write half of [`save_result`], called with the results
/// lock held.
fn merge_result(cache: &Path, result: &VoiceResult) -> Result<(), String> {
    let mut held = results(cache)?;
    held.rows
        .retain(|row| row.variant != result.variant || row.corpus.sha256 != result.corpus.sha256);
    held.rows.push(result.clone());
    sort_newest_first(&mut held.rows);
    write_json(cache, VOICE_RESULTS_FILE, &held)
}

/// The dry report: the live speaking variant and its install record (or
/// that `[tts]` is off), then every candidate with its size, whether it is
/// measured on the current public corpus, and what a run would fetch.
/// Nothing is downloaded beyond installing the bundled public corpus under
/// the bench cache.
pub fn dry_report(config_dir: &Path, app_support: &Path) -> Result<String, String> {
    let live = live_speaking(config_dir, app_support)?;
    let cache = bench_cache_dir(app_support);
    let public_dir = cache.join("public-corpus");
    forge_dictate::bench::install_public_corpus(&cache)
        .map_err(|error| format!("the bundled public corpus could not be installed: {error}"))?;
    let corpus = forge_dictate::bench::corpus(
        Tier::Public,
        &app_support.join("dictate-diagnostics"),
        &app_support.join("dictate-read-aloud"),
        &public_dir,
    )
    .map_err(|error| format!("the public corpus could not be read: {error}"))?;
    let held = results(&cache)?;
    let file = results_file(&cache);

    let mut lines = Vec::new();
    lines.push("=== voice sweep discovery (no download) ===".to_owned());
    if live.enabled {
        let variant = live.variant.variant;
        let source = source_label(&live.source);
        let install = match &live.install {
            Some(record) => {
                format!("install record present ({}, {} voices)", record.model, record.voices.len())
            }
            None => "no install record".to_owned(),
        };
        lines.push(format!("live speaking: {variant} (source: {source}); {install}"));
    } else {
        lines.push(
            "live speaking: off ([tts] enabled is false; the voice sweep refuses until it is on)"
                .to_owned(),
        );
    }
    let clips = corpus.id.clips;
    let seconds = corpus.id.audio_seconds;
    let sha = corpus.id.sha256.as_str();
    lines.push(format!("current public corpus: sha256 {sha}, {clips} clips, {seconds}s"));
    let rows = held.rows.len();
    lines.push(format!("results: {rows} rows in {}", file.display()));
    lines.push("candidates:".to_owned());
    for candidate in candidates() {
        let name = candidate.variant;
        let quant = candidate.quant;
        let size = candidate.size;
        let measured = held.rows.iter().any(|row| row.variant == name && row.corpus.sha256 == sha);
        let state = if measured {
            "measured on the current corpus"
        } else {
            "not measured on the current corpus"
        };
        let cache_file = cache.join(VOICE_CACHE_DIR).join(candidate.file);
        let fetch = if cache_file.is_file() {
            format!("cached at {}", cache_file.display())
        } else {
            format!("would fetch {} -> {}", candidate.spec().url, cache_file.display())
        };
        lines.push(format!("  {name} {quant} {size} bytes: {state}; {fetch}"));
    }
    Ok(lines.join("\n"))
}

/// Load one speaking variant from the bench cache, run the speaking loop over
/// the bundled public corpus against the live dictation pair, and return its
/// row. The candidate's model file is fetched into the bench cache only when
/// it is absent there.
///
/// Blocks and drives its own tokio runtime, so it must be called from a
/// synchronous context, never from inside a tokio runtime.
pub fn bench_variant(
    config_dir: &Path,
    app_support: &Path,
    variant: &SpeakingVariant,
) -> Result<VoiceResult, String> {
    let settings = tts_settings(config_dir)?;
    if !settings.enabled {
        return Err("[tts] enabled = false: the speaking role is off on this machine, so the \
                    bench has no live voices to read"
            .to_owned());
    }
    let live_variant = match settings.configured_variant()? {
        Some(variant) => variant,
        None => SpeakingVariant::pinned(),
    };
    let LiveSnapshot { roles, speaking } = resolved_live(config_dir, app_support)?;
    let install = speaking
        .into_iter()
        .find(|record| record.variant == live_variant.variant)
        .ok_or_else(|| {
            format!(
                "the live speaking model {} is not installed; its voices cannot be read",
                live_variant.variant
            )
        })?;
    let Some(models_dir) = settings.models_dir() else {
        return Err("no speaking models directory resolves: [tts] models_dir is unset and there \
                    is no platform cache directory"
            .to_owned());
    };

    let cache = bench_cache_dir(app_support);
    let candidate_dir = cache.join(VOICE_CACHE_DIR);
    std::fs::create_dir_all(&candidate_dir)
        .map_err(|error| format!("{}: {error}", candidate_dir.display()))?;
    safe_file_name(variant.file)?;
    let model_file = candidate_dir.join(variant.file);
    if !model_file.is_file() {
        fetch_verified(&variant.spec().url, variant.sha256, &cache, &model_file)?;
    }

    let voices_dir = models_dir.join("voices");
    let digests =
        std::iter::once((model_file.clone(), variant.sha256.to_owned()))
            .chain(install.voices.iter().map(|voice| {
                (voices_dir.join(format!("{}.bin", voice.name)), voice.sha256.clone())
            }))
            .collect();
    let files = forge_tts::ModelFiles::new(model_file, voices_dir).with_digests(digests);
    let engine = forge_tts::KokoroTts::load(&files).map_err(|error| error.to_string())?;

    forge_dictate::bench::install_public_corpus(&cache)
        .map_err(|error| format!("the bundled public corpus could not be installed: {error}"))?;
    let takes_dir = roles
        .config
        .diagnostics_dir
        .clone()
        .unwrap_or_else(|| app_support.join("dictate-diagnostics"));
    let read_aloud_dir = app_support.join("dictate-read-aloud");
    let corpus = forge_dictate::bench::corpus(
        Tier::Public,
        &takes_dir,
        &read_aloud_dir,
        &cache.join("public-corpus"),
    )
    .map_err(|error| format!("the public corpus could not be read: {error}"))?;
    let clips: Vec<BenchClip> = corpus
        .clips
        .iter()
        .filter_map(|clip| clip.truth.clone())
        .map(|transcript| BenchClip { transcript })
        .collect();
    if clips.is_empty() {
        return Err("nothing to bench: the bundled public corpus holds no clips".to_owned());
    }

    let mut cfg = roles.config.clone();
    cfg.diagnostics_dir = None;
    let recognizer = forge_dictate::Engine::new(cfg).map_err(|error| error.to_string())?;
    recognizer.wait_ready().map_err(|error| error.to_string())?;

    // A recognizer failure is the bench's failure, not a clip the model said
    // nothing on: the first one is kept and the run settles with it, so a
    // broken pair never reads as a perfect score.
    let heard_error: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let transcribe = |pcm: &[f32], rate: u32| {
        let record = |said: String| {
            if let Ok(mut slot) = heard_error.lock()
                && slot.is_none()
            {
                *slot = Some(said);
            }
            String::new()
        };
        let resampled = match forge_dictate::resample_mono(pcm, rate, forge_dictate::SAMPLE_RATE) {
            Ok(resampled) => resampled,
            Err(error) => return record(error.to_string()),
        };
        match recognizer
            .transcribe(forge_dictate::Samples::mono(resampled))
            .and_then(forge_dictate::Ticket::recv)
        {
            Ok(forge_dictate::Outcome::Transcript(transcript)) => transcript.text,
            Ok(other) => record(format!("a clip produced no transcript: {other:?}")),
            Err(error) => record(error.to_string()),
        }
    };
    // The setup above is blocking (the download client, both model loads,
    // the recognizer's threads). Only the bench loop is async, so it gets a
    // runtime of its own built after that setup, never an enclosing one.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("the voice bench runtime did not build: {error}"))?;
    let outcome = runtime
        .block_on(forge_tts::bench::run(&engine, &clips, transcribe, |_| ControlFlow::Continue(())))
        .map_err(|error| error.to_string());
    if let Some(said) = heard_error.lock().ok().and_then(|slot| slot.clone()) {
        return Err(said);
    }
    let metrics = outcome?;
    Ok(VoiceResult {
        variant: variant.variant.to_owned(),
        metrics,
        corpus: corpus.id,
        at: rfc3339_now(),
    })
}

fn rfc3339_now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// The results' one sort key, newest first: parseable stamps order by the
/// instant they name, unparseable ones follow, ordered by their string.
fn newest_first(a: &VoiceResult, b: &VoiceResult) -> Ordering {
    let format = time::format_description::well_known::Rfc3339;
    match (time::OffsetDateTime::parse(&a.at, &format), time::OffsetDateTime::parse(&b.at, &format))
    {
        (Ok(a_at), Ok(b_at)) => b_at.cmp(&a_at),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => b.at.cmp(&a.at),
    }
}

fn sort_newest_first(rows: &mut [VoiceResult]) {
    rows.sort_by(newest_first);
}

/// A sibling of `path` whose name carries this process and a counter, so two
/// runs staging the same file never write over each other.
fn staging_path(path: &Path, extension: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().map(std::ffi::OsStr::to_os_string).unwrap_or_default();
    name.push(format!(".{}.{sequence}.{extension}", std::process::id()));
    path.with_file_name(name)
}

/// Whether `path` sits inside `root`, judged lexically: a `..` in the
/// remainder would escape the cache, so it refuses rather than resolving.
fn within_root(root: &Path, path: &Path) -> bool {
    let Ok(remainder) = path.strip_prefix(root) else {
        return false;
    };
    !remainder.components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    })
}

/// The lowercase hex sha256 of a file's bytes.
fn file_sha256(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0_u8; 1 << 20];
    loop {
        let read =
            file.read(&mut buffer).map_err(|error| format!("{}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Verify the downloaded `staged` bytes against `sha256` and move them onto
/// `dest`, which must sit under `cache_root`.
///
/// A mismatch removes `staged` and leaves `dest` absent, so a failed check
/// never leaves a file a later run would load. A destination outside
/// `cache_root` is refused before anything is read or moved.
fn place_verified(
    staged: &Path,
    dest: &Path,
    sha256: &str,
    cache_root: &Path,
) -> Result<(), String> {
    if !within_root(cache_root, dest) {
        return Err(format!(
            "{}: the destination is outside the bench cache {}",
            dest.display(),
            cache_root.display()
        ));
    }
    let actual = file_sha256(staged)?;
    if actual.eq_ignore_ascii_case(sha256) {
        std::fs::rename(staged, dest).map_err(|error| format!("{}: {error}", dest.display()))
    } else {
        let _ = std::fs::remove_file(staged);
        Err(format!("the download's sha256 is {actual}, and the entry declares {sha256}"))
    }
}

/// Download `url` into `dest` under `cache_root`, checking its bytes against
/// `sha256`. The download lands in a `.part` file beside `dest` and is renamed
/// over it only after the digest matches, so a failed or mismatched download
/// never leaves a file the next run would load.
fn fetch_verified(url: &str, sha256: &str, cache_root: &Path, dest: &Path) -> Result<(), String> {
    if !within_root(cache_root, dest) {
        return Err(format!(
            "{}: the destination is outside the bench cache {}",
            dest.display(),
            cache_root.display()
        ));
    }
    let dir = dest
        .parent()
        .ok_or_else(|| format!("{}: the cache path has no parent directory", dest.display()))?;
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let partial = staging_path(dest, "part");

    let outcome = download_to(url, &partial).and_then(|()| {
        place_verified(&partial, dest, sha256, cache_root)
            .map_err(|error| format!("{url}: {error}"))
    });
    if outcome.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    outcome
}

/// Stream `url` into `partial`. The caller verifies the bytes and places
/// them; this only fetches.
fn download_to(url: &str, partial: &Path) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(3600))
        .user_agent(format!("{}/{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| format!("the Hub client did not build: {error}"))?;
    let mut response = client.get(url).send().map_err(|error| format!("{url}: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("{url}: the Hub answered {}", response.status()));
    }
    let mut file = std::fs::File::create(partial)
        .map_err(|error| format!("{}: {error}", partial.display()))?;
    let mut buffer = vec![0_u8; 1 << 20];
    loop {
        let read = response.read(&mut buffer).map_err(|error| format!("{url}: {error}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|error| format!("{}: {error}", partial.display()))?;
    }
    Ok(())
}

/// Write one JSON file under `dir`, beside and renamed over.
fn write_json<T: Serialize>(dir: &Path, name: &str, value: &T) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let body = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("{name} did not serialise: {error}"))?;
    let path = dir.join(name);
    let partial = staging_path(&path, "tmp");
    let outcome = std::fs::write(&partial, body)
        .map_err(|error| format!("{}: {error}", partial.display()))
        .and_then(|()| {
            std::fs::rename(&partial, &path).map_err(|error| format!("{}: {error}", path.display()))
        });
    if outcome.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_dictate::bench::CorpusId;
    use forge_tts::bench::TtsBenchResult;
    use std::path::PathBuf;

    fn voice_result(variant: &str, sha: &str, at: &str, wer: f64) -> VoiceResult {
        VoiceResult {
            variant: variant.to_owned(),
            metrics: TtsBenchResult {
                clips: 2,
                round_trip_wer: wer,
                first_audio_ms: 100,
                realtime_factor: 5.0,
                peak_rss_bytes: 1024,
            },
            corpus: CorpusId { clips: 2, audio_seconds: 3, sha256: sha.to_owned() },
            at: at.to_owned(),
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(bytes))
    }

    /// The dry report's line for one candidate variant.
    fn candidate_line<'a>(report: &'a str, variant: &str) -> &'a str {
        report
            .lines()
            .find(|line| line.trim_start().starts_with(variant))
            .unwrap_or_else(|| panic!("no line for {variant}: {report}"))
    }

    /// The bench evaluates the engine's own three variants, not a set of its
    /// own.
    #[test]
    fn the_candidates_are_the_engines_three_variants() {
        let listed: Vec<(&str, &str)> = candidates().iter().map(|v| (v.variant, v.quant)).collect();
        assert_eq!(
            listed,
            vec![
                ("kokoro-82m-fp32", "fp32"),
                ("kokoro-82m-fp16", "fp16"),
                ("kokoro-82m-int8", "int8"),
            ]
        );
    }

    /// Results start empty, a missing file reads as empty, and saving merges
    /// by `(variant, corpus.sha256)`: the same key replaces its row and the
    /// rows stay newest first.
    #[test]
    fn results_start_empty_and_merge_by_variant_and_corpus() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(results_file(dir.path()), dir.path().join("voice-results.json"));
        assert_eq!(results(dir.path()).unwrap(), VoiceResults::default());

        let older = voice_result("kokoro-82m-fp16", "aaa", "2026-12-01T00:00:00Z", 0.2);
        let newer = voice_result("kokoro-82m-int8", "aaa", "2026-12-02T00:00:00Z", 0.1);
        save_result(dir.path(), &older).unwrap();
        save_result(dir.path(), &newer).unwrap();
        let held = results(dir.path()).unwrap();
        assert_eq!(held.rows.len(), 2);
        assert_eq!(held.rows[0].variant, "kokoro-82m-int8", "newest first");
        assert_eq!(held.rows[1].variant, "kokoro-82m-fp16");

        let replaced = voice_result("kokoro-82m-fp16", "aaa", "2026-12-03T00:00:00Z", 0.05);
        save_result(dir.path(), &replaced).unwrap();
        let held = results(dir.path()).unwrap();
        assert_eq!(held.rows.len(), 2, "the same key replaced its row");
        assert_eq!(
            held.rows[0].variant, "kokoro-82m-fp16",
            "the replaced row re-sorts newest first"
        );
        assert_eq!(held.rows[0].metrics.round_trip_wer, 0.05);
        assert_eq!(held.rows[1].variant, "kokoro-82m-int8");

        let other_corpus = voice_result("kokoro-82m-fp16", "bbb", "2026-11-01T00:00:00Z", 0.3);
        save_result(dir.path(), &other_corpus).unwrap();
        let held = results(dir.path()).unwrap();
        assert_eq!(held.rows.len(), 3, "a different corpus is a row of its own");
        assert_eq!(held.rows[2].corpus.sha256, "bbb");
    }

    /// A save waits for the results lock before touching the file: held by
    /// another run, the row neither lands nor settles.
    #[test]
    fn save_result_waits_for_the_results_lock() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join(VOICE_RESULTS_LOCK);
        let holder = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .unwrap();
        holder.lock().unwrap();

        let (started, entered) = std::sync::mpsc::channel();
        let (finished, done) = std::sync::mpsc::channel();
        let cache = dir.path().to_path_buf();
        let saver = std::thread::spawn(move || {
            let row = voice_result("kokoro-82m-fp16", "aaa", "2026-12-01T00:00:00Z", 0.2);
            // Signal just before the save so the window below opens with the
            // saver running, not while it waits for a core.
            let _ = started.send(());
            let saved = save_result(&cache, &row);
            let _ = finished.send(());
            saved
        });
        entered
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the saver reached save_result");
        assert!(
            done.recv_timeout(std::time::Duration::from_secs(1)).is_err(),
            "save_result finished while another holder held the results lock",
        );
        assert_eq!(
            results(dir.path()).unwrap(),
            VoiceResults::default(),
            "the row landed while another holder held the results lock",
        );

        holder.unlock().unwrap();
        done.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the save proceeds once the lock is released");
        saver.join().unwrap().unwrap();
        let held = results(dir.path()).unwrap();
        assert_eq!(held.rows.len(), 1);
        assert_eq!(held.rows[0].variant, "kokoro-82m-fp16");
    }

    /// Two runs saving at once keep every row: each save merges over the
    /// rows the other landed rather than overwriting them.
    #[test]
    fn concurrent_saves_keep_every_row() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().to_path_buf();
        let start = std::sync::Arc::new(std::sync::Barrier::new(2));
        let workers: Vec<_> = (0..2)
            .map(|worker| {
                let cache = cache.clone();
                let start = std::sync::Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    for round in 0..25 {
                        let variant = format!("kokoro-82m-v{worker}-{round}");
                        let at = format!("2026-12-{:02}T00:00:00Z", round + 1);
                        let row = voice_result(&variant, "aaa", &at, 0.1);
                        save_result(&cache, &row).unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let held = results(dir.path()).unwrap();
        assert_eq!(held.rows.len(), 50, "a concurrent save lost another run's rows");
    }

    /// A results file whose stamps mix parseable and unparseable values sorts
    /// by one total order: parseable rows newest first, unparseable rows
    /// after them by their string, and the comparator never panics.
    #[test]
    fn mixed_parseable_and_unparseable_stamps_sort_by_one_total_order() {
        let dir = tempfile::tempdir().unwrap();
        let held = VoiceResults {
            rows: vec![
                voice_result("unparseable-late", "sha", "not-a-date", 0.0),
                voice_result("oldest", "sha", "2026-12-01T00:00:00Z", 0.0),
                voice_result("unparseable-first", "sha", "zzz", 0.0),
                voice_result("newest", "sha", "2026-12-03T00:00:00Z", 0.0),
                voice_result("middle", "sha", "2026-12-02T00:00:00Z", 0.0),
                voice_result("unparseable-last", "sha", "garbage", 0.0),
            ],
        };
        std::fs::write(results_file(dir.path()), serde_json::to_vec(&held).unwrap()).unwrap();

        let rows = results(dir.path()).unwrap().rows;
        let ordered: Vec<&str> = rows.iter().map(|row| row.variant.as_str()).collect();
        assert_eq!(
            ordered,
            vec![
                "newest",
                "middle",
                "oldest",
                "unparseable-first",
                "unparseable-late",
                "unparseable-last",
            ]
        );
    }

    /// A machine laid out the way forge leaves it: a config dir carrying
    /// `forge.toml` with the given `[tts]` keys, and an app-support store a
    /// running forge holds.
    struct Machine {
        _root: tempfile::TempDir,
        db: forge_workspace::store::Db,
        config_dir: PathBuf,
        app_support: PathBuf,
    }

    impl Machine {
        fn with_tts(tts: &str) -> Self {
            let root = tempfile::tempdir().unwrap();
            let config_dir = root.path().join("claude");
            std::fs::create_dir_all(config_dir.join("forge")).unwrap();
            std::fs::write(
                config_dir.join("forge/forge.toml"),
                format!(
                    "[[orgs]]\nname = \"Personal\"\naccounts = [\"Stargate\"]\n\n\
                     [[orgs.projects]]\nname = \"forge\"\npath = \"~/Projects/forge\"\n\n\
                     [[accounts]]\ndisplay_name = \"Stargate\"\ntoken = \"t\"\n\
                     models = [\"claude-sonnet-5\"]\nprovider = \"anthropic\"\n\n\
                     [tts]\n{tts}"
                ),
            )
            .unwrap();
            let app_support = root.path().join("support");
            std::fs::create_dir_all(app_support.join("stores")).unwrap();
            let db = forge_workspace::store::Db::open(&forge_workspace::store::path_for(
                &app_support,
                &config_dir,
            ))
            .unwrap();
            Self { _root: root, db, config_dir, app_support }
        }
    }

    /// The dry report states when speech is off, rather than naming a live
    /// variant the sweep would refuse, and still lists every candidate.
    #[test]
    fn the_dry_report_states_when_speech_is_off() {
        let machine = Machine::with_tts("enabled = false\n");

        let report = dry_report(&machine.config_dir, &machine.app_support).unwrap();

        assert!(
            report.contains(
                "live speaking: off ([tts] enabled is false; the voice sweep refuses until it is \
                 on)"
            ),
            "{report}"
        );
        assert!(report.contains("candidates:"), "{report}");
        for candidate in candidates() {
            assert!(
                report.contains(candidate.variant),
                "{} is listed: {report}",
                candidate.variant
            );
        }
    }

    /// The dry report names whether `[tts] speaking_model` chose the live
    /// variant or the compiled pin did.
    #[test]
    fn the_dry_report_names_the_live_speaking_source() {
        let pinned = Machine::with_tts("enabled = true\n");
        let report = dry_report(&pinned.config_dir, &pinned.app_support).unwrap();
        let expected =
            format!("live speaking: {} (source: pin);", SpeakingVariant::pinned().variant);
        assert!(report.contains(&expected), "{report}");

        let configured =
            Machine::with_tts("enabled = true\nspeaking_model = \"kokoro-82m-fp16\"\n");
        let report = dry_report(&configured.config_dir, &configured.app_support).unwrap();
        assert!(report.contains("live speaking: kokoro-82m-fp16 (source: config);"), "{report}");
    }

    /// The dry report names, per candidate, whether it is measured on the
    /// current public corpus and whether its model file is cached or would
    /// be fetched, and names the live speaking install record it read.
    #[test]
    fn the_dry_report_names_what_is_measured_and_what_the_install_carries() {
        let machine = Machine::with_tts("enabled = true\n");
        let cache = bench_cache_dir(&machine.app_support);
        forge_dictate::bench::install_public_corpus(&cache).unwrap();
        let corpus = forge_dictate::bench::corpus(
            Tier::Public,
            &machine.app_support.join("dictate-diagnostics"),
            &machine.app_support.join("dictate-read-aloud"),
            &cache.join("public-corpus"),
        )
        .unwrap();
        let current_sha = corpus.id.sha256.clone();

        let pinned = SpeakingVariant::pinned();
        forge_workspace::store::speaking_models::record_installed(
            &machine.db,
            &SpeakingInstall {
                variant: pinned.variant.to_owned(),
                revision: "test-revision".to_owned(),
                model: pinned.file.to_owned(),
                model_size: pinned.size,
                model_sha256: pinned.sha256.to_owned(),
                voices: vec![
                    forge_workspace::tts::VoiceFile {
                        name: "af_heart".to_owned(),
                        size: 1,
                        sha256: "aa".to_owned(),
                    },
                    forge_workspace::tts::VoiceFile {
                        name: "bf_emma".to_owned(),
                        size: 2,
                        sha256: "bb".to_owned(),
                    },
                ],
                at: "2026-12-01T00:00:00Z".to_owned(),
            },
        )
        .unwrap();

        // One candidate measured on the current corpus and cached, one
        // measured on a stale corpus only, and the third unmeasured.
        let measured = candidates()[0];
        let stale = candidates()[1];
        let unmeasured = candidates()[2];
        save_result(
            &cache,
            &voice_result(measured.variant, &current_sha, "2026-12-02T00:00:00Z", 0.1),
        )
        .unwrap();
        save_result(
            &cache,
            &voice_result(stale.variant, "stale-corpus", "2026-12-01T00:00:00Z", 0.2),
        )
        .unwrap();
        let cached_file = cache.join(VOICE_CACHE_DIR).join(measured.file);
        std::fs::create_dir_all(cached_file.parent().unwrap()).unwrap();
        std::fs::write(&cached_file, b"weights").unwrap();

        let report = dry_report(&machine.config_dir, &machine.app_support).unwrap();

        let measured_line = candidate_line(&report, measured.variant);
        assert!(
            measured_line.contains(": measured on the current corpus; cached at "),
            "{measured_line}"
        );
        assert!(measured_line.contains(&cached_file.display().to_string()), "{measured_line}");
        let stale_line = candidate_line(&report, stale.variant);
        assert!(
            stale_line.contains(": not measured on the current corpus; would fetch "),
            "{stale_line}"
        );
        let unmeasured_line = candidate_line(&report, unmeasured.variant);
        assert!(
            unmeasured_line.contains(": not measured on the current corpus; would fetch "),
            "{unmeasured_line}"
        );

        assert!(
            report.contains(&format!("current public corpus: sha256 {current_sha},")),
            "{report}"
        );
        assert!(
            report.contains(&format!("results: 2 rows in {}", results_file(&cache).display())),
            "{report}"
        );
        assert!(
            report.contains(&format!("install record present ({}, 2 voices)", pinned.file)),
            "{report}"
        );
    }

    /// A matching digest renames the staged download onto its destination
    /// inside the cache root.
    #[test]
    fn a_matching_digest_renames_the_staged_download_into_place() {
        let cache = tempfile::tempdir().unwrap();
        let dest = cache.path().join("voice").join("model.onnx");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let staged = cache.path().join("voice").join("model.onnx.1.0.part");
        std::fs::write(&staged, b"weights").unwrap();

        place_verified(&staged, &dest, &sha256_hex(b"weights"), cache.path()).unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"weights");
        assert!(!staged.exists(), "the staged file moved onto the destination");
    }

    /// A mismatched digest leaves neither the destination nor the staged
    /// file.
    #[test]
    fn a_mismatched_digest_leaves_no_destination_and_no_staged_file() {
        let cache = tempfile::tempdir().unwrap();
        let dest = cache.path().join("voice").join("model.onnx");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let staged = cache.path().join("voice").join("model.onnx.1.0.part");
        std::fs::write(&staged, b"weights").unwrap();

        let error = place_verified(&staged, &dest, "0000", cache.path()).unwrap_err();

        assert!(error.contains("declares"), "{error}");
        assert!(!dest.exists(), "nothing lands on a mismatch");
        assert!(!staged.exists(), "the staged file is removed");
    }

    /// A destination outside the supplied cache root is refused before
    /// anything moves, whether by an unrelated path or through `..`.
    #[test]
    fn a_destination_outside_the_cache_root_is_refused() {
        let cache = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let staged = cache.path().join("model.onnx.1.0.part");
        std::fs::write(&staged, b"weights").unwrap();
        let digest = sha256_hex(b"weights");

        let escaped = cache.path().join("..").join("model.onnx");
        for dest in [outside.path().join("model.onnx"), escaped] {
            let error = place_verified(&staged, &dest, &digest, cache.path()).unwrap_err();
            assert!(error.contains("outside the bench cache"), "{error}");
            assert!(!dest.exists(), "nothing lands outside the cache");
        }
        assert!(staged.exists(), "a refused placement does not consume the staged file");
    }
}
