//! The dictate gates: end-to-end runs against the real shipped
//! weights, ignored by default because they need 1.5 GB of models. The
//! clip is made with macOS `say`, so the whole module is macOS-only;
//! the file-level cfg rather than one per test keeps the helpers from
//! going dead-code on other platforms under `-D warnings`.
//!
//! ```bash
//! cargo run -p forge-dictate --release --example fetch
//! cargo nextest run -p forge-dictate --release --run-ignored all -E 'test(gate)'
//! ```
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;
use std::time::Duration;

use crate::{Config, ConfigBuilder, Engine, Error, Outcome, Samples};
use sha2::{Digest, Sha256};

/// Dictation-style speech: ten distinct paragraphs, eight seconds of
/// pause between them, about four minutes all told - well past where a
/// single-pass decode derails. Paragraph openings double as the
/// completeness probes.
const LONG_SCRIPT: &str = "\
Okay, opening with the workspace layout. The crates are layered acyclically, primitives is a pure data leaf, the sdk speaks stream json to the claude subprocess, the env crate owns the environment reads and the agent owns cloud, the workspace orchestrates sessions, and the client draws them.
[[slnc 8000]]
Second paragraph, about the single instance guard. The flock lives on a machine local lockfile under app support, never on the config dir, because a sync daemon applying an incoming change rewrites files by rename and would swap the lock inode out from under a running forge.
[[slnc 8000]]
Third paragraph, config versus state. Forge toml is the only config file, it is read only and safe to sync, while crons, workers, usage cache and the spinner override live in one redb database that churns about once a minute and must never be synced.
[[slnc 8000]]
Fourth paragraph, the dictate crate. It is a leaf that owns model fetching, transcription with a cohere encoder decoder, and normalization with s one mini, and it may not depend on any other forge crate; microphone capture at sixteen kilohertz belongs to the capture leaf, which it takes the sample rate from.
[[slnc 8000]]
Fifth paragraph, the capture cap. Thirty minutes is reserved eagerly at four bytes a sample because the audio callback must not allocate, an hour would be two hundred nineteen megabytes, and past the cap the recorder stops itself and flags the take as truncated.
[[slnc 8000]]
Sixth paragraph, the engine worker. One job runs at a time, weights load on the worker thread, cancellation is a token per job, teardown discards the backlog rather than draining it, and the join in drop keeps ggml from tripping its metal assert.
[[slnc 8000]]
Seventh paragraph, the normalizer. It rewrites raw recognition output into clean text using the whole sentence shape, a failure falls back to the raw words, and the budget is one point three times the prompt plus thirty two tokens.
[[slnc 8000]]
Eighth paragraph, the level meter. The read is take and reset, so each poll answers the loudest sample since the last read, which is what a bar per window wants, and the old all time peak froze the meter on the first syllable.
[[slnc 8000]]
Ninth paragraph, wire conformance. The baselines are live captures, replay guarantees every inbound line round trips through the decoder without unknown lines, and a committed capture carries whatever the capture machine printed.
[[slnc 8000]]
Tenth paragraph, closing. The release recipe bumps the workspace version and tags locally but never pushes, the book is deployed on every push to main, and a scoped change must not alter anything else observable, that is the whole walk through, thanks.
[[slnc 2000]]
";

const LONG_OPENERS: &[&str] = &[
    "opening with the workspace",
    "single instance guard",
    "config versus state",
    "the dictate crate",
    "capture cap",
    "engine worker",
    "the normalizer",
    "level meter",
    "wire conformance",
    "whole walk",
];

/// Twelve paragraphs, eleven of them followed by an eight second pause,
/// about four and a half minutes: long enough to cross the window ceiling
/// twice AND to put the joined text over the normalizer's chunk ceiling,
/// so the streamed gate exercises the chunked pass over several pieces.
/// The first four openings are the join-completeness probes: the first
/// and second land in one segment, the rest in the pieces after it, so
/// every landed text proves the join carried them.
const PIPELINE_SCRIPT: &str = "\
Okay, first paragraph, the segmenter. A long take is cut at the quietest pause before it reaches the window ceiling, and each segment is queued for recognition while the microphone is still recording, so the words for what was just said are already done before the speaker stops.
[[slnc 8000]]
Second paragraph, the join. Every segment keeps its raw recognition text, and at the stop the raw texts are joined and normalized once, so a sentence crossing a cut is repaired with the context around it and nothing is ever rewritten twice.
[[slnc 8000]]
Third paragraph, the tally. While the speaker talks, the status row counts the segments that have settled, and the total appears only when the take is stopped, because a live recording cannot know how many pieces it will produce.
[[slnc 8000]]
Fourth paragraph, the tail. When the speaker stops, only the last unfinished stretch still owes a transcript, so the wait after the stop is a second or two rather than the whole take.
[[slnc 8000]]
Fifth paragraph, the assert. The gate recomputes the chunked pass over the recorded join and compares it with the text the take landed and the normalization record on disk, so a wiring that dropped either half is caught rather than trusted.
[[slnc 8000]]
Sixth paragraph, the lifecycle. A take starts from a keypress, the client pushes frames to the server, the server meters and segments them, and the stop hands back one ticket over the whole transcript.
[[slnc 8000]]
Seventh paragraph, the diagnostics. Each take writes its capture, the raw text per window, the joined input and the final text into one directory named by a millisecond stamp, so a bad take is opened rather than replayed.
[[slnc 8000]]
Eighth paragraph, the release. The server and the client carry one version, the book is rebuilt with the client pages, and a scoped change may not alter anything else observable.
[[slnc 8000]]
Ninth paragraph, the normalizer. It rewrites the joined text in bounded pieces so a long take cannot derail it into a repetition loop, and any piece it cannot trust keeps its raw words.
[[slnc 8000]]
Tenth paragraph, the fault. The take keeps a record of how many pieces the rewrite used and why any piece fell back, so a reader opens the record instead of replaying the audio.
[[slnc 8000]]
Eleventh paragraph, the cancellation. Abandoning a take stops the rewrite between pieces rather than finishing work nobody will read, and the abandoned take keeps no directory behind it.
[[slnc 8000]]
Twelfth paragraph, the ending. Every paragraph in this clip exists so the joined transcript crosses several rewrite pieces while the take still proves it lost no words along the way, that is the whole walk through, thanks.
[[slnc 2000]]
";

/// `the tail` is probed loosely: the recognizer spells it `the tale`.
///
/// The eight later paragraphs exist only to push the join over the
/// normalizer's chunk ceiling; they are not probes, because the
/// recognizer's spelling of their openings drifts under this clip
/// (measured 2026-12-08: "seventh paragraph" did not survive).
const PIPELINE_OPENERS: &[&str] = &[
    "first paragraph, the segmenter",
    "second paragraph, the join",
    "third paragraph, the tally",
    "fourth paragraph, the",
];

/// The clip for `script`, regenerated whenever the script changes.
/// `label` separates the gates' files so two gates running in
/// parallel cannot rename each other's clip out from under them.
/// Recipe if you would rather make one by hand:
/// `say -v Samantha -r 145 -o clip.aiff -f script.txt`
/// then `afconvert -f WAVE -d LEI16@16000 -c 1 clip.aiff clip.wav`.
///
/// The wav lands via write-temp-then-rename: a run killed mid-convert
/// must not leave a truncated clip that every later run trusts.
fn ensure_clip(label: &str, script: &str) -> PathBuf {
    let tag = hex::encode(Sha256::digest(script.as_bytes()))[..8].to_owned();
    let wav = std::env::temp_dir().join(format!("forge-dictate-gate-{label}-{tag}.wav"));
    if wav.exists() {
        return wav;
    }
    let text = std::env::temp_dir().join(format!("forge-dictate-gate-{label}-{tag}.txt"));
    let aiff = std::env::temp_dir().join(format!("forge-dictate-gate-{label}-{tag}.aiff"));
    let part = std::env::temp_dir().join(format!("forge-dictate-gate-{label}-{tag}.wav.part"));
    std::fs::write(&text, script).expect("the say script must be writable");
    let said = std::process::Command::new("say")
        .args(["-v", "Samantha", "-r", "145", "-o"])
        .arg(&aiff)
        .arg("-f")
        .arg(&text)
        .status()
        .is_ok_and(|s| s.success());
    let converted = said
        && std::process::Command::new("afconvert")
            .args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
            .arg(&aiff)
            .arg(&part)
            .status()
            .is_ok_and(|s| s.success());
    if !converted {
        let _ = std::fs::remove_file(&part);
        panic!(
            "the gate clip could not be made: `say`/`afconvert` are unavailable or failed, \
             and a gate that runs nothing must not read green. Make the clip by hand \
             (recipe in this module's comment) or restore the tools."
        );
    }
    std::fs::rename(&part, &wav).expect("the finished clip must rename into place");
    wav
}

fn read_clip(label: &str, script: &str) -> Vec<f32> {
    let wav = ensure_clip(label, script);
    let mut reader =
        hound::WavReader::new(std::fs::File::open(&wav).expect("the clip must be readable"))
            .expect("the clip must parse");
    reader.samples::<i16>().map(|s| f32::from(s.expect("a sample")) / 32768.0).collect()
}

/// The real take that exposed the unflagged loop, committed under assets/ with
/// the maintainer's approval (2026-12-16).
fn real_take_clip() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/gates/take-1797354812955.wav")
}

fn read_take_clip() -> Vec<f32> {
    let path = real_take_clip();
    let mut reader =
        hound::WavReader::new(std::fs::File::open(&path).expect("the take clip is readable"))
            .expect("the take clip parses");
    reader.samples::<i16>().map(|s| f32::from(s.expect("a sample")) / 32768.0).collect()
}

/// What the recovered take must carry: the lost tail reaches both raw and
/// normalized text, the loop phrase lands once, the looped copy is gone, and
/// the normalizer pass over the recovered join neither falls back nor differs.
/// Probes are words absent from the pre-fix join; "Ethernet port" is not one,
/// because pre-fix window 0 already carries it.
fn assert_recovered_take(transcript: &crate::Transcript) {
    assert!(!transcript.truncated, "a recovered take must not be flagged truncated");
    let asr = transcript.asr.to_lowercase();
    let text = transcript.text.to_lowercase();
    for probe in ["different thing", "guests", "overall"] {
        assert!(
            asr.contains(probe),
            "recognition must carry {probe:?} - the lost tail was dropped: {asr}"
        );
        assert!(text.contains(probe), "normalized text must carry {probe:?}: {text}");
    }
    let loop_phrase = "just like how someone would get access to everything";
    assert_eq!(
        asr.matches(loop_phrase).count(),
        1,
        "the loop phrase must land once in ASR, not repeat: {asr}"
    );
    assert_eq!(
        text.matches(loop_phrase).count(),
        1,
        "the loop phrase must land once in text, not repeat: {text}"
    );
    assert!(
        !asr.contains("if they are in the mainland."),
        "the looped sentence must not land: {asr}"
    );
    assert!(transcript.stages.normalize.is_some(), "the normalizer must run on the recovered join");
    let normalizer_path = dirs::cache_dir()
        .map(|d| d.join("forge-dictate").join(Config::default().normalizer.expect("shipped").file))
        .expect("cache");
    let normalizer =
        crate::normalize::Normalizer::load(&normalizer_path).expect("the normalizer must load");
    let chunked = normalizer
        .normalize_chunked(
            &transcript.asr,
            Config::default().normalize_options,
            crate::normalize::CHUNK_TOKENS,
            None,
            &|| false,
        )
        .expect("the recovered join must normalize");
    assert!(
        chunked.fallbacks.is_empty(),
        "the recovered join must normalize without a fallback, got {:?}",
        chunked.fallbacks
    );
    assert_eq!(
        transcript.text, chunked.text,
        "landed text must be exactly the chunked normalizer pass over the recovered join"
    );
}

fn shipped_weights_on_disk() {
    for spec in [Config::default().asr_model, Config::default().normalizer.expect("shipped")] {
        let path =
            dirs::cache_dir().map(|d| d.join("forge-dictate").join(&spec.file)).expect("cache");
        assert!(
            path.exists(),
            "{} is not on disk at {}. This gate does not fetch - run prepare() first.",
            spec.file,
            path.display()
        );
    }
}

/// The long-take gate: a multi-minute take must land COMPLETE over the
/// direct path. Before windowing, a single-pass decode of this clip
/// derailed into repetition loops and skip-ahead re-syncs that dropped
/// whole paragraphs, with `truncated` false and nothing flagged.
#[test]
#[ignore = "needs the ASR weights; generates a ~4 min `say` clip on first run"]
fn a_long_take_gate_lands_complete() {
    shipped_weights_on_disk();
    let pcm = read_clip("long", LONG_SCRIPT);
    #[allow(clippy::cast_precision_loss)]
    let audio = pcm.len() as f64 / f64::from(crate::SAMPLE_RATE);
    eprintln!("gate clip: {audio:.1}s");

    let engine = Engine::new(Config::default()).expect("engine must start");
    engine.wait_ready().expect("the weights must load");
    let ticket = engine.transcribe(Samples::mono(pcm)).expect("queued");
    let outcome = ticket.recv().expect("the take must be answered");

    let Outcome::Transcript(transcript) = outcome else {
        panic!("a spoken take must not read as silence: {outcome:?}");
    };
    assert!(!transcript.truncated, "no window may outrun its decode budget");
    assert!(
        transcript.stages.audio.as_secs_f64() > 200.0,
        "the gate clip must actually be a long take, got {:?}",
        transcript.stages.audio
    );
    let asr_lower = transcript.asr.to_lowercase();
    let text_lower = transcript.text.to_lowercase();
    for opener in LONG_OPENERS {
        assert!(
            asr_lower.contains(opener),
            "the recognition must carry the paragraph at {opener:?} - words were lost"
        );
        assert!(
            text_lower.contains(opener),
            "the normalized text must carry the paragraph at {opener:?}"
        );
    }
    eprintln!(
        "gate: asr {} words, text {} words - complete",
        transcript.asr.split_whitespace().count(),
        transcript.text.split_whitespace().count()
    );
}

/// The stream-fed gate: the pipelined take, fed through
/// `capture_stream` as the socket feeds it - a segment must settle
/// while the take is still open, every probed paragraph must survive the
/// join, and the landed text must be exactly the chunked normalizer pass
/// over the recorded join.
#[test]
#[ignore = "needs the ASR weights; generates a ~4.5 minute `say` clip on first run"]
fn a_streamed_take_gate_transcribes_while_recording() {
    shipped_weights_on_disk();
    let pcm = read_clip("pipeline", PIPELINE_SCRIPT);
    let audio_seconds = pcm.len() / crate::SAMPLE_RATE as usize;
    eprintln!("gate clip: {audio_seconds}s");
    assert!(audio_seconds > 70, "the clip must cross the window ceiling, got {audio_seconds}s");

    let diagnostics = tempfile::tempdir().unwrap();
    let cfg = ConfigBuilder::new().diagnostics_dir(diagnostics.path()).build();
    let engine = Engine::new(cfg).expect("engine must start");
    engine.wait_ready().expect("the weights must load");
    let mut stream = engine.capture_stream().expect("the engine must take a stream");
    let progress = stream.capture.take_progress().expect("the capture carries a progress stream");

    // The whole clip, pushed at ten times real time, polling progress
    // as it goes. A segment settling before the last push is the
    // overlap proof: recognition ran while the stream was still open,
    // not after it closed.
    let mut steps = Vec::new();
    let mut settled_early = false;
    for chunk in pcm.chunks(crate::SAMPLE_RATE as usize) {
        assert!(stream.sink.push_mono(chunk), "every frame below the cap must be kept");
        while let Ok(step) = progress.try_recv() {
            steps.push(step);
        }
        settled_early |= steps.iter().any(|step| step.done >= 1);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(settled_early, "a segment must settle while the stream is still open: {steps:?}");
    assert!(
        steps.iter().all(|step| step.total.is_none()),
        "a live take cannot know its total, got {steps:?}"
    );
    eprintln!("gate: segment settled during the stream after {steps:?}");

    let ticket = stream.capture.finish().expect("the take must finish");
    let outcome = ticket.recv().expect("the take must be answered");
    let Outcome::Transcript(transcript) = outcome else {
        panic!("a spoken take must not read as silence: {outcome:?}");
    };
    assert!(!transcript.truncated, "no segment may outrun its decode budget");

    // Completeness across the join.
    let asr_lower = transcript.asr.to_lowercase();
    let text_lower = transcript.text.to_lowercase();
    for opener in PIPELINE_OPENERS {
        assert!(
            asr_lower.contains(opener),
            "the recognition must carry the paragraph at {opener:?} - the join lost words"
        );
        assert!(
            text_lower.contains(opener),
            "the normalized text must carry the paragraph at {opener:?}"
        );
    }

    while let Ok(step) = progress.try_recv() {
        steps.push(step);
    }
    let Some(last) = steps.last() else { panic!("the take must report its progress: {steps:?}") };
    assert_eq!(
        last.done,
        last.total.expect("the stop must make the total known"),
        "the final step is the completed take, got {steps:?}"
    );

    // Rewrite the join, never the segments: the diagnostics store holds the
    // exact normalizer input for this streamed take, and the landed text
    // must be what the chunked pass over it produces - not a per-segment
    // rewrite.
    let take_dir = std::fs::read_dir(diagnostics.path())
        .expect("the diagnostics store must exist")
        .find_map(|entry| Some(entry.ok()?.path()))
        .expect("one take record");
    let joined =
        std::fs::read_to_string(take_dir.join("joined.txt")).expect("the join is recorded");
    let text = std::fs::read_to_string(take_dir.join("text.txt")).expect("the text is recorded");
    let normalizer_path = dirs::cache_dir()
        .map(|d| d.join("forge-dictate").join(Config::default().normalizer.expect("shipped").file))
        .expect("cache");
    let normalizer =
        crate::normalize::Normalizer::load(&normalizer_path).expect("the normalizer must load");
    let chunked = normalizer
        .normalize_chunked(
            &joined,
            Config::default().normalize_options,
            crate::normalize::CHUNK_TOKENS,
            None,
            &|| false,
        )
        .expect("the recorded join must normalize");
    assert!(
        chunked.chunks > 1,
        "the gate clip's join must exceed one chunk, or this gate is the pre-chunking pass"
    );
    assert!(
        chunked.fallbacks.is_empty(),
        "a clean spoken take must not need a fallback, got {:?}",
        chunked.fallbacks
    );
    assert_eq!(
        text, chunked.text,
        "a streamed take's landed text must be exactly the chunked pass over its join"
    );
    assert_eq!(transcript.text, text, "the take's answer must be the text the store recorded");

    // The normalization record is the wiring's own evidence: chunks,
    // fallback count and reasons must match the pass recomputed over the
    // recorded join. Without this, dropping the field at either write site
    // stays green.
    let meta: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(take_dir.join("meta.json")).expect("meta.json is recorded"),
    )
    .expect("meta.json parses");
    assert_eq!(meta["normalization"]["chunks"], chunked.chunks, "the recorded chunk count");
    assert_eq!(
        meta["normalization"]["fell_back"],
        chunked.fallbacks.len(),
        "the recorded fallback count"
    );
    let reasons: Vec<String> =
        chunked.fallbacks.iter().map(|reason| reason.as_str().to_owned()).collect();
    assert_eq!(
        meta["normalization"]["reasons"],
        serde_json::json!(reasons),
        "the recorded fallback reasons"
    );
}

/// Cancelling a pipelined take mid-flight must END it: the abandoned
/// take's own answer is what discriminates. With working cancellation
/// every outstanding job aborts and the take answers `Cancelled`; with
/// broken cancellation the backlog decodes fully and the take answers
/// `Ok` - so the answer's shape is the assertion, not the clock. The
/// deadline only bounds a hang: the models run ~80x realtime, so a
/// fully decoded backlog and an aborted one are both far inside it.
/// The engine must still work afterwards.
#[test]
#[ignore = "needs the ASR weights; generates a ~4.5 minute `say` clip on first run"]
fn a_pipelined_cancel_gate_ends_cleanly() {
    shipped_weights_on_disk();
    let pcm = read_clip("cancel", PIPELINE_SCRIPT);
    let engine = Engine::new(Config::default()).expect("engine must start");
    engine.wait_ready().expect("the weights must load");
    let mut stream = engine.capture_stream().expect("the engine must take a stream");
    let progress = stream.capture.take_progress().expect("the capture carries a progress stream");

    // The clip at the gates' own pace, polling progress as it goes, and
    // stopped at the first settled segment: the cancel below needs
    // segments still owed, not a finished take.
    let mut steps = Vec::new();
    let mut settled_early = false;
    for chunk in pcm.chunks(crate::SAMPLE_RATE as usize) {
        assert!(stream.sink.push_mono(chunk), "every frame below the cap must be kept");
        while let Ok(step) = progress.try_recv() {
            steps.push(step);
        }
        settled_early |= steps.iter().any(|step| step.done >= 1);
        if settled_early {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(settled_early, "a segment must settle while the stream is still open: {steps:?}");

    // Stop while segments are still owed, then cancel and DEMAND the
    // take's answer instead of dropping it unread.
    let ticket = stream.capture.finish().expect("the take must finish");
    ticket.cancel_token().cancel();
    let (answered, waiting) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = answered.send(ticket.recv());
    });
    let answer = waiting
        .recv_timeout(Duration::from_secs(120))
        .expect("a cancelled take must still resolve, not hang");
    assert!(
        matches!(&answer, Err(Error::Cancelled)),
        "a cancelled pipelined take must answer Cancelled, not decode its backlog: {answer:?}"
    );

    // The engine takes another take and answers it - a real one, so
    // the cancellation demonstrably left working weights behind.
    let second = engine.capture_stream().expect("the engine must take another take");
    drop(second);
    let outcome = engine
        .transcribe(crate::Samples::mono(vec![0.5; crate::SAMPLE_RATE as usize]))
        .expect("queued")
        .recv()
        .expect("the engine must still answer");
    assert!(matches!(outcome, Outcome::NoAudio { .. } | Outcome::Transcript(_)));
}

#[test]
fn the_repetition_gate_fixture_is_the_known_take() {
    let bytes = std::fs::read(real_take_clip()).expect("the committed fixture must be readable");
    assert_eq!(bytes.len(), 2_812_204, "the committed fixture must be the marked take");
    let digest = hex::encode(Sha256::digest(&bytes));
    assert_eq!(
        digest, "fbe2c7f7be1b92cf2246ed1335e8d70d9edb11b9c5339611e19e53991afab414",
        "the committed fixture bytes must not change"
    );
    let reader = hound::WavReader::new(std::io::Cursor::new(bytes.as_slice()))
        .expect("the fixture must parse");
    let spec = reader.spec();
    assert_eq!(
        (spec.channels, spec.sample_rate, spec.bits_per_sample),
        (1, 16_000, 16),
        "the fixture must be 16 kHz mono i16"
    );
    assert_eq!(reader.len(), 1_406_080, "the fixture must be the 87.88 s take");
}

/// The real take that landed a five-copy loop unflagged. After the fix the
/// split retry recovers the missing tail through the direct path.
#[test]
#[ignore = "needs the ASR weights; the fixture is committed"]
fn a_repetition_loop_gate_recovers_the_lost_tail() {
    shipped_weights_on_disk();
    let pcm = read_take_clip();
    let diagnostics = tempfile::tempdir().unwrap();
    let cfg = ConfigBuilder::new().diagnostics_dir(diagnostics.path()).build();
    let engine = Engine::new(cfg).expect("engine must start");
    engine.wait_ready().expect("the weights must load");
    let outcome = engine
        .transcribe(Samples::mono(pcm))
        .expect("queued")
        .recv()
        .expect("the take must be answered");
    let Outcome::Transcript(transcript) = outcome else {
        panic!("a spoken take must not read as silence: {outcome:?}");
    };
    assert_recovered_take(&transcript);
}

/// The live capture path: the same take pushed through `capture_stream` so
/// the segmenter/worker join recovers the tail too.
#[test]
#[ignore = "needs the ASR weights; the fixture is committed"]
fn a_streamed_repetition_loop_gate_recovers_the_lost_tail() {
    shipped_weights_on_disk();
    let pcm = read_take_clip();
    let audio_seconds = pcm.len() / crate::SAMPLE_RATE as usize;
    assert!(
        (80..90).contains(&audio_seconds),
        "the fixture must be the 87.88 s take, got {audio_seconds}s"
    );
    let diagnostics = tempfile::tempdir().unwrap();
    let cfg = ConfigBuilder::new().diagnostics_dir(diagnostics.path()).build();
    let engine = Engine::new(cfg).expect("engine must start");
    engine.wait_ready().expect("the weights must load");
    let stream = engine.capture_stream().expect("the engine must take a stream");
    for chunk in pcm.chunks(crate::SAMPLE_RATE as usize) {
        assert!(stream.sink.push_mono(chunk), "every frame below the cap must be kept");
        std::thread::sleep(Duration::from_millis(100));
    }
    let ticket = stream.capture.finish().expect("the take must finish");
    let outcome = ticket.recv().expect("the take must be answered");
    let Outcome::Transcript(transcript) = outcome else {
        panic!("a spoken take must not read as silence: {outcome:?}");
    };
    assert_recovered_take(&transcript);
}
