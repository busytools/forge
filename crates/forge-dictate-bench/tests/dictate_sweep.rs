//! The dictate exploration bench, headless.
//!
//! `#[ignore]`d because it needs the live models on disk, and the full run
//! needs the network and the run's download budget. `just dictate-sweep`
//! runs the full sweep; `just dictate-sweep-dry` refreshes the feed and
//! prints the candidates without downloading; `just dictate-sweep-live`
//! benches the installed live models alone.
//!
//! **It measures the models the live roles resolve to on this machine**,
//! off a copy of the store the running server holds. It never writes that
//! store or the server's catalogue cache: its results go to a JSON file
//! under the bench cache, and its candidates are downloaded there, never
//! into the models directory.
//!
//! **One table per model**: the tier, its clips, its audio seconds, the
//! word error rate where the words are known, the term accuracy where the
//! corpus has it, the mean divergence on the saved takes, the realtime
//! factor, and the takes where a candidate's words differ from the in-use
//! model's, with both texts.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};

use forge_dictate::Config;
use forge_dictate::bench::{Corpus, Tier};
use forge_dictate_bench::live::{
    BenchRole, BenchTarget, LiveRoles, config_for, installed_records, resolved_live_roles,
};
use forge_dictate_bench::sweep::{
    Candidate, DownloadReport, ModelReport, SweepReport, TestedPair, TestedState, answer_a,
    answer_c, bench_cache_dir, clean_download, divergence, download_candidate,
    installed_not_in_use, load_smoke, load_tested, one_model_answer, percent, proposal,
    retain_file, save_tested, search_hugging_face, select_candidates, select_direct, smoke_gate,
    tier_report, write_live_report, write_report,
};
use forge_workspace::DictateRole;
use forge_workspace::install::ActiveFrom;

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

/// The live roles the running forge resolves, read off a store copy.
fn live_roles() -> LiveRoles {
    resolved_live_roles(&config_dir(), &app_support()).unwrap_or_else(|error| {
        panic!("the live dictate roles must resolve before a sweep can measure them: {error}")
    })
}

/// Where one role's model came from, in the words a stdout reader needs.
fn source_of(live: &LiveRoles, role: DictateRole) -> String {
    match live.models.iter().find(|(runner, _)| *runner == role).map(|(_, model)| &model.from) {
        Some(ActiveFrom::Config { key, variant }) => {
            format!("pinned by [dictate] {key} = \"{variant}\"")
        }
        Some(ActiveFrom::Pin) => "the compiled pin".to_owned(),
        None => "no role".to_owned(),
    }
}

/// The live roles a sweep measures, with where each came from.
fn print_live_roles(live: &LiveRoles) {
    let asr = &live.config.asr_model.file;
    let asr_source = source_of(live, DictateRole::Transcribing);
    println!("live transcribing: {asr}  ({asr_source})");
    let cleanup = live.config.normalizer.as_ref().map_or("none", |model| model.file.as_str());
    let cleanup_source = source_of(live, DictateRole::Normalization);
    println!("live cleanup: {cleanup}  ({cleanup_source})");
}

/// The language dictation runs, from `[dictate] language`.
fn language(live: &LiveRoles) -> String {
    live.config.language.clone().unwrap_or_else(|| "en".to_owned())
}

/// The live pair's config with the bench's own stores off: a bench run must
/// not write takes into the corpus it scores.
fn live_pair_config(live: &LiveRoles) -> Config {
    let mut cfg = live.config.clone();
    cfg.models_dir = Some(live.models_dir.clone());
    cfg.diagnostics_dir = None;
    cfg.digest_cache_dir = None;
    cfg
}

/// The live ASR alone, which is the one-model question's candidate.
fn without_normalizer(live: &LiveRoles) -> Config {
    let mut cfg = live_pair_config(live);
    cfg.normalizer = None;
    cfg
}

/// The config one downloaded candidate runs under. The normalizer is the
/// live one, linked into the bench cache; `with_normalizer` false removes
/// it, which is the one-model run.
fn candidate_config(
    live: &LiveRoles,
    cache: &Path,
    file: &str,
    with_normalizer: bool,
) -> Result<Config, String> {
    let base = live_pair_config(live);
    let target = BenchTarget { file: file.to_owned(), role: BenchRole::Transcribing };
    let mut cfg = config_for(&base, cache, &target).map_err(|error| error.to_string())?;
    cfg.models_dir = Some(cache.to_path_buf());
    if !with_normalizer {
        cfg.normalizer = None;
    }
    Ok(cfg)
}

/// Link the live normalizer into the bench cache, so one engine can load
/// the candidate's ASR and the live normalizer from one directory.
fn link_live_normalizer(live: &LiveRoles, cache: &Path) -> Result<(), String> {
    let Some(normalizer) = &live.config.normalizer else {
        return Ok(());
    };
    let source = live.models_dir.join(&normalizer.file);
    let dest = cache.join(&normalizer.file);
    // A link that is present but dangling is replaced: it would make every
    // with-normalizer bench fail and the candidate be deleted for a reason
    // the model did not cause.
    if let Ok(metadata) = std::fs::symlink_metadata(&dest) {
        let resolves = metadata.file_type().is_symlink() && dest.exists();
        if resolves {
            return Ok(());
        }
        std::fs::remove_file(&dest).map_err(|error| format!("{}: {error}", dest.display()))?;
    }
    std::fs::create_dir_all(cache).map_err(|error| format!("{}: {error}", cache.display()))?;
    std::os::unix::fs::symlink(&source, &dest)
        .map_err(|error| format!("{}: {error}", dest.display()))
}

fn corpus_for(tier: Tier, live: &LiveRoles) -> Result<Corpus, String> {
    let app = app_support();
    let takes =
        live.config.diagnostics_dir.clone().unwrap_or_else(|| app.join("dictate-diagnostics"));
    let read_aloud = app.join("dictate-read-aloud");
    let public = live.models_dir.join("public-corpus");
    forge_dictate::bench::corpus(tier, &takes, &read_aloud, &public)
        .map_err(|error| error.to_string())
}

fn tier_label(tier: Tier) -> &'static str {
    match tier {
        Tier::Consensus => "consensus",
        Tier::ReadAloud => "read_aloud",
        Tier::Public => "public",
    }
}

/// Run one config over the three tiers and fold the table.
fn bench_three_tiers(
    cfg: &Config,
    live: &LiveRoles,
    label: String,
    source: &str,
) -> Result<ModelReport, String> {
    let mut tiers = Vec::new();
    let mut disagreements = Vec::new();
    for tier in [Tier::Consensus, Tier::Public, Tier::ReadAloud] {
        let corpus = corpus_for(tier, live)?;
        let (metrics, clips) = forge_dictate::bench::run_with_clips(cfg, &corpus, |_| {
            std::ops::ControlFlow::Continue(())
        })
        .map_err(|error| format!("{label} on {}: {error}", tier_label(tier)))?;
        let (mean_divergence, diffs) = divergence(&clips, &corpus);
        tiers.push(tier_report(tier_label(tier), &metrics, mean_divergence));
        disagreements.extend(diffs);
    }
    Ok(ModelReport { label, source: source.to_owned(), tiers, disagreements, one_model: None })
}

fn live_files(live: &LiveRoles) -> Vec<String> {
    let mut files = vec![live.config.asr_model.file.clone()];
    if let Some(normalizer) = &live.config.normalizer {
        files.push(normalizer.file.clone());
    }
    files
}

fn sweep_budget() -> u64 {
    std::env::var("DICTATE_SWEEP_BUDGET_BYTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(2 * 1024 * 1024 * 1024)
}

fn now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn public_clip(live: &LiveRoles) -> Vec<f32> {
    let public = live.models_dir.join("public-corpus");
    forge_dictate::bench::public_corpus(&public)
        .expect("the installed public slice must read")
        .into_iter()
        .next()
        .map(|clip| clip.audio)
        .unwrap_or_default()
}

/// The records the live roles do not run, off a store copy.
fn prunable(live: &LiveRoles) -> Result<Vec<String>, String> {
    let records = installed_records(&config_dir(), &app_support())?;
    Ok(installed_not_in_use(&records, &live_files(live)))
}

/// The prune list, or a stated reason it could not be read. A store copy
/// that cannot be read must not read as "nothing to prune".
fn prunable_or_stated(live: &LiveRoles) -> Vec<String> {
    match prunable(live) {
        Ok(files) => files,
        Err(reason) => {
            println!("installed records could not be read: {reason}");
            Vec::new()
        }
    }
}

/// One transient failure: reported, cleaned, and never recorded, so the
/// next run retries it.
fn record_transient(
    report: &mut SweepReport,
    candidate: &Candidate,
    source: &str,
    reason: String,
    cache: &Path,
) {
    let reason = with_cleanup(reason, clean_download(cache, &candidate.file));
    report.downloaded.push(DownloadReport {
        variant: candidate.variant.clone(),
        quant: candidate.quant.clone(),
        file: candidate.file.clone(),
        size: candidate.size,
        sha256: candidate.sha256.clone(),
        source: source.to_owned(),
        outcome: "transient".to_owned(),
        retained: false,
        reason: Some(reason),
    });
}

/// A reason with a failed delete stated after it, so a report never claims
/// a file was removed when it was not.
fn with_cleanup(reason: String, cleanup: Result<(), String>) -> String {
    match cleanup {
        Ok(()) => reason,
        Err(failure) => format!("{reason}; the file could not be deleted: {failure}"),
    }
}

/// A deterministic verdict before or at the smoke (unloadable) or at the
/// bench (failed): recorded, cleaned, never benched again by this state.
fn record_verdict(
    report: &mut SweepReport,
    tested: &mut TestedState,
    candidate: &Candidate,
    source: &str,
    outcome: &str,
    reason: String,
    cache: &Path,
) {
    let reason = with_cleanup(reason, clean_download(cache, &candidate.file));
    report.downloaded.push(DownloadReport {
        variant: candidate.variant.clone(),
        quant: candidate.quant.clone(),
        file: candidate.file.clone(),
        size: candidate.size,
        sha256: candidate.sha256.clone(),
        source: source.to_owned(),
        outcome: outcome.to_owned(),
        retained: false,
        reason: Some(reason),
    });
    tested.record(TestedPair {
        variant: candidate.variant.clone(),
        quant: candidate.quant.clone(),
        at: now(),
        outcome: outcome.to_owned(),
    });
}

/// A bench that produced a result: kept as a proposal or deleted.
fn record_bench(
    report: &mut SweepReport,
    tested: &mut TestedState,
    candidate: &Candidate,
    source: &str,
    retained: bool,
    cache: &Path,
) {
    let reason = if retained {
        None
    } else {
        match clean_download(cache, &candidate.file) {
            Ok(()) => None,
            Err(failure) => Some(format!("the file could not be deleted: {failure}")),
        }
    };
    report.downloaded.push(DownloadReport {
        variant: candidate.variant.clone(),
        quant: candidate.quant.clone(),
        file: candidate.file.clone(),
        size: candidate.size,
        sha256: candidate.sha256.clone(),
        source: source.to_owned(),
        outcome: "benched".to_owned(),
        retained,
        reason,
    });
    tested.record(TestedPair {
        variant: candidate.variant.clone(),
        quant: candidate.quant.clone(),
        at: now(),
        outcome: "benched".to_owned(),
    });
}

fn print_model(model: &ModelReport) {
    let label = &model.label;
    let source = &model.source;
    println!("\n--- {label} ({source}) ---");
    println!(
        "{:<12} {:>5} {:>8} {:>9} {:>9} {:>13} {:>8}",
        "tier", "clips", "audio", "WER", "terms", "divergence", "RTF"
    );
    for row in &model.tiers {
        let tier = &row.tier;
        let clips = row.clips;
        let audio = format!("{:.1}s", row.audio_seconds);
        let wer = percent(row.wer);
        let terms = percent(row.term_accuracy);
        let divergence = percent(row.mean_divergence);
        let xrt = row.xrt_wall;
        println!(
            "{tier:<12} {clips:>5} {audio:>8} {wer:>9} {terms:>9} {divergence:>13} {xrt:>8.1}x"
        );
    }
    if let Some(answer) = &model.one_model {
        println!("one-model: {answer}");
    }
    if model.disagreements.is_empty() {
        return;
    }
    println!("takes where the words differ:");
    for row in &model.disagreements {
        let clip = row.clip;
        let take = &row.take;
        let candidate = &row.candidate;
        let in_use = &row.in_use;
        println!("  clip {clip} (take {take}): candidate {candidate:?} vs in-use {in_use:?}");
    }
}

fn print_report(report: &SweepReport, live: &LiveRoles) {
    let at = &report.at;
    println!("\n=== dictate sweep {at} ===");
    print_live_roles(live);
    if let Some(release) = &report.feed_release {
        let unreadable = report.feed_skipped;
        println!("feed release {release}; {unreadable} unreadable documents");
    }
    if report.budget_bytes > 0 {
        let budget = report.budget_bytes;
        println!("budget: {budget} bytes");
    }
    if !report.candidates.is_empty() {
        println!("candidates:");
        for candidate in &report.candidates {
            println!("  {candidate}");
        }
    }
    for model in &report.models {
        print_model(model);
    }
    if !report.answers.is_empty() {
        println!("\nplan answers:");
        for answer in &report.answers {
            println!("  {answer}");
        }
    }
    if report.downloaded.is_empty() {
        println!("\nno candidate was downloaded");
    } else {
        println!("\ndownloads:");
        for row in &report.downloaded {
            let variant = &row.variant;
            let quant = &row.quant;
            let file = &row.file;
            let source = &row.source;
            let outcome = &row.outcome;
            let disposition = if row.retained {
                "kept"
            } else if row
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("could not be deleted"))
            {
                "delete failed"
            } else {
                "deleted"
            };
            let reason = row.reason.as_deref().unwrap_or("");
            println!("  {variant} {quant} -> {file}: {source} {outcome} ({disposition}) {reason}");
        }
    }
    if !report.proposed.is_empty() {
        println!("\nproposals (nothing switched):");
        for proposed in &report.proposed {
            println!("  {proposed}");
        }
    }
    if !report.installed_not_in_use.is_empty() {
        println!("\ninstalled but not in use:");
        for file in &report.installed_not_in_use {
            println!("  {file}");
        }
    }
}

/// One direct hit's candidate is unverified; the report says so and the feed
/// stays the recommendation source.
fn direct_selection(
    catalogue: &forge_dictate::catalogue::Catalogue,
    tested: &TestedState,
    budget: u64,
) -> forge_dictate_bench::sweep::Selection {
    let mut families: Vec<String> = Vec::new();
    for entry in &catalogue.entries {
        if !entry.family.is_empty() && !families.contains(&entry.family) {
            families.push(entry.family.clone());
        }
    }
    let hits = search_hugging_face(&families, 5).unwrap_or_default();
    select_direct(&hits, tested, budget, 2)
}

/// The real sweep over the installed live models: the pair and the ASR
/// alone over the saved takes and the known-word tiers, with no feed and no
/// download. Its report is `live-results.json`, apart from the full run's.
#[test]
#[ignore = "needs the live models on disk; run via just dictate-sweep-live"]
fn dictate_sweep_live() {
    let live = live_roles();
    let app = app_support();
    let cache = bench_cache_dir(&app);
    forge_dictate::bench::install_public_corpus(&live.models_dir)
        .expect("the bundled public slice installs");

    let pair = bench_three_tiers(
        &live_pair_config(&live),
        &live,
        "live ASR+normalizer".to_owned(),
        "live",
    )
    .expect("the live pair must load");
    let mut alone = bench_three_tiers(
        &without_normalizer(&live),
        &live,
        "live ASR (no normalizer)".to_owned(),
        "live",
    )
    .expect("the live ASR must load");
    let answer = one_model_answer(&alone, &pair);
    alone.one_model = Some(answer.clone());

    let report = SweepReport {
        at: now(),
        feed_release: None,
        feed_skipped: 0,
        budget_bytes: 0,
        candidates: Vec::new(),
        answers: vec![format!("live ASR (no normalizer): {answer}")],
        downloaded: Vec::new(),
        models: vec![pair, alone],
        proposed: Vec::new(),
        installed_not_in_use: prunable_or_stated(&live),
    };
    print_report(&report, &live);
    write_live_report(&cache, &report).expect("the report must write");
    let path = cache.join(forge_dictate_bench::sweep::LIVE_RESULTS_FILE);
    println!("\nwrote {}", path.display());
}

/// The discovery dry run: refresh the feed, diff it against the tested
/// state, and print the candidates. Nothing is downloaded and the server's
/// catalogue cache is not touched.
#[test]
#[ignore = "needs the network; run via just dictate-sweep-dry"]
fn dictate_sweep_discovery() {
    let live = live_roles();
    let app = app_support();
    let cache = bench_cache_dir(&app);
    let source = forge_dictate::catalogue::CatalogueSource::default();
    let catalogue =
        forge_dictate::catalogue::fetch_catalogue(&source).expect("the feed must refresh");
    let tested = load_tested(&cache);
    let budget = sweep_budget();
    let selection = select_candidates(
        &catalogue.entries,
        &tested,
        &live_files(&live),
        &language(&live),
        budget,
        2,
    );

    println!("\n=== dictate sweep discovery (no download) ===");
    print_live_roles(&live);
    let release = catalogue.release.as_deref().unwrap_or("unknown");
    let entries = catalogue.entries.len();
    let unreadable = catalogue.skipped;
    let tested_count = tested.pairs.len();
    println!("feed release {release}: {entries} entries, {unreadable} unreadable documents");
    println!("tested state: {tested_count} pairs");
    let selected = selection.candidates.len();
    let bytes = selection.bytes;
    println!("budget: {budget} bytes; selected {selected} candidates for {bytes} bytes");
    for candidate in &selection.candidates {
        let variant = &candidate.variant;
        let quant = &candidate.quant;
        let size = candidate.size;
        let speed = candidate.speed.unwrap_or(0.0);
        let measured = candidate.measured_on.as_deref().unwrap_or("undated");
        println!("  {variant} {quant}: {size} bytes, {speed:.1}x, measured {measured}");
    }
    if !selection.skipped.is_empty() {
        println!("not taken:");
        for skip in &selection.skipped {
            let variant = &skip.variant;
            let quant = &skip.quant;
            let reason = &skip.reason;
            println!("  {variant} {quant}: {reason}");
        }
    }
    let stale = prunable_or_stated(&live);
    if !stale.is_empty() {
        println!("installed but not in use:");
        for file in &stale {
            println!("  {file}");
        }
    }
    if std::env::var("DICTATE_SWEEP_DIRECT").is_ok() {
        let direct = direct_selection(&catalogue, &tested, budget);
        let hits = direct.candidates.len();
        println!("direct hits: {hits} (unverified, each must pass the load smoke)");
        for candidate in &direct.candidates {
            let variant = &candidate.variant;
            let quant = &candidate.quant;
            let size = candidate.size;
            println!("  {variant} {quant}: {size} bytes");
        }
    }
}

/// The full run: refresh the feed, take at most two candidates within the
/// budget, download them into the bench cache, smoke each one, bench what
/// loads over the takes and the known-word tiers, answer the plan's three
/// questions, and delete what did not clear either bar.
#[test]
#[ignore = "needs the live models, the network and the run's budget; run via just dictate-sweep"]
fn dictate_sweep() {
    let live = live_roles();
    let app = app_support();
    let cache = bench_cache_dir(&app);
    forge_dictate::bench::install_public_corpus(&live.models_dir)
        .expect("the bundled public slice installs");

    let source = forge_dictate::catalogue::CatalogueSource::default();
    let catalogue =
        forge_dictate::catalogue::fetch_catalogue(&source).expect("the feed must refresh");
    let mut tested = load_tested(&cache);
    let budget = sweep_budget();
    let mut selection = select_candidates(
        &catalogue.entries,
        &tested,
        &live_files(&live),
        &language(&live),
        budget,
        2,
    );
    // The feed is the recommendation source; the direct Hub search is the
    // fallback for a week the feed has nothing new, behind its own opt-in.
    // Every direct hit must pass the same load smoke before its bench.
    if selection.candidates.is_empty() && std::env::var("DICTATE_SWEEP_DIRECT").is_ok() {
        selection = direct_selection(&catalogue, &tested, budget);
    }

    let pair = bench_three_tiers(
        &live_pair_config(&live),
        &live,
        "live ASR+normalizer".to_owned(),
        "live",
    )
    .expect("the live pair must load");
    let mut alone = bench_three_tiers(
        &without_normalizer(&live),
        &live,
        "live ASR (no normalizer)".to_owned(),
        "live",
    )
    .expect("the live ASR must load");
    alone.one_model = Some(one_model_answer(&alone, &pair));
    let live_pair = pair.clone();
    let live_alone = alone.clone();

    let candidates: Vec<String> = selection
        .candidates
        .iter()
        .map(|candidate| {
            let variant = &candidate.variant;
            let quant = &candidate.quant;
            format!("{variant} {quant}")
        })
        .collect();
    let mut report = SweepReport {
        at: now(),
        feed_release: catalogue.release.clone(),
        feed_skipped: catalogue.skipped,
        budget_bytes: budget,
        candidates,
        answers: Vec::new(),
        downloaded: Vec::new(),
        models: vec![pair, alone],
        proposed: Vec::new(),
        installed_not_in_use: prunable_or_stated(&live),
    };

    let clip = public_clip(&live);
    link_live_normalizer(&live, &cache)
        .expect("the live normalizer must link into the bench cache");

    for candidate in &selection.candidates {
        let source_label = candidate.source.label();
        let spec = match candidate.spec(&source) {
            Ok(spec) => spec,
            Err(reason) => {
                record_transient(&mut report, candidate, source_label, reason, &cache);
                continue;
            }
        };
        let path = match download_candidate(candidate, &spec, &cache) {
            Ok(path) => path,
            Err(reason) => {
                record_transient(&mut report, candidate, source_label, reason, &cache);
                continue;
            }
        };
        let with_normalizer = match candidate_config(&live, &cache, &candidate.file, true) {
            Ok(cfg) => cfg,
            Err(reason) => {
                record_transient(&mut report, candidate, source_label, reason, &cache);
                continue;
            }
        };
        let no_normalizer = match candidate_config(&live, &cache, &candidate.file, false) {
            Ok(cfg) => cfg,
            Err(reason) => {
                record_transient(&mut report, candidate, source_label, reason, &cache);
                continue;
            }
        };
        if let Err(reason) = smoke_gate(&path, || load_smoke(&no_normalizer, &clip)) {
            record_verdict(
                &mut report,
                &mut tested,
                candidate,
                source_label,
                "unloadable",
                reason,
                &cache,
            );
            continue;
        }

        let file = &candidate.file;
        let with = match bench_three_tiers(
            &with_normalizer,
            &live,
            format!("{file} + normalizer"),
            source_label,
        ) {
            Ok(model) => model,
            Err(reason) => {
                record_verdict(
                    &mut report,
                    &mut tested,
                    candidate,
                    source_label,
                    "failed",
                    reason,
                    &cache,
                );
                continue;
            }
        };
        let mut without = match bench_three_tiers(
            &no_normalizer,
            &live,
            format!("{file} (no normalizer)"),
            source_label,
        ) {
            Ok(model) => model,
            Err(reason) => {
                record_verdict(
                    &mut report,
                    &mut tested,
                    candidate,
                    source_label,
                    "failed",
                    reason,
                    &cache,
                );
                continue;
            }
        };
        let b = one_model_answer(&without, &live_pair);
        without.one_model = Some(b.clone());
        let a = answer_a(&with, &live_alone);
        let c = answer_c(&with, &without);
        let variant = &candidate.variant;
        let quant = &candidate.quant;
        report.answers.push(format!("{variant} {quant}: {a}; {b}; {c}"));

        let kept = retain_file(&with, &without, &live_alone, &live_pair);
        if let Some(proposed) = proposal(&with, &without, &live_alone, &live_pair, source_label) {
            report.proposed.push(proposed);
        }
        record_bench(&mut report, &mut tested, candidate, source_label, kept, &cache);
        report.models.push(with);
        report.models.push(without);
    }

    print_report(&report, &live);
    save_tested(&cache, &tested).expect("the tested state must write");
    write_report(&cache, &report).expect("the report must write");
    let path = cache.join(forge_dictate_bench::sweep::RESULTS_FILE);
    println!("\nwrote {}", path.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(file: &str) -> Candidate {
        candidate_with_quant(file, "Q4_K_M")
    }

    fn candidate_with_quant(file: &str, quant: &str) -> Candidate {
        Candidate {
            source: forge_dictate_bench::sweep::CandidateSource::Feed,
            variant: "test".to_owned(),
            display_name: "test".to_owned(),
            family: "test".to_owned(),
            quant: quant.to_owned(),
            file: file.to_owned(),
            size: 100,
            sha256: None,
            url: Some("https://weights.invalid/test.gguf".to_owned()),
            published_repo: None,
            speed: None,
            measured_on: None,
            download_count: None,
        }
    }

    /// A transient failure is reported and its file cleaned, but never
    /// recorded: the next run retries it.
    #[test]
    fn a_transient_failure_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a-Q4_K_M.gguf");
        std::fs::write(&file, b"weights").unwrap();
        let mut report = SweepReport::default();
        let candidate = candidate("a-Q4_K_M.gguf");

        record_transient(
            &mut report,
            &candidate,
            "feed",
            "the network dropped".to_owned(),
            dir.path(),
        );

        assert_eq!(report.downloaded.len(), 1);
        assert_eq!(report.downloaded[0].outcome, "transient");
        assert!(!file.exists(), "the file is cleaned");
    }

    /// A deterministic failure is recorded and its file cleaned.
    #[test]
    fn a_deterministic_failure_is_recorded_and_cleaned() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a-Q4_K_M.gguf");
        std::fs::write(&file, b"weights").unwrap();
        let mut report = SweepReport::default();
        let mut tested = TestedState::default();
        let candidate = candidate("a-Q4_K_M.gguf");

        record_verdict(
            &mut report,
            &mut tested,
            &candidate,
            "feed",
            "failed",
            "the bench failed".to_owned(),
            dir.path(),
        );

        assert_eq!(report.downloaded[0].outcome, "failed");
        assert!(!file.exists(), "the file is cleaned");
        assert!(tested.has("test", "Q4_K_M"), "a deterministic failure is recorded");
    }

    /// A losing bench deletes its file; a retained one keeps it.
    #[test]
    fn a_losing_bench_deletes_and_a_retained_bench_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let mut report = SweepReport::default();
        let mut tested = TestedState::default();
        let losing = candidate_with_quant("losing-Q4_K_M.gguf", "Q4_K_M");
        let kept = candidate_with_quant("kept-Q8_0.gguf", "Q8_0");
        let losing_file = dir.path().join(&losing.file);
        let kept_file = dir.path().join(&kept.file);
        std::fs::write(&losing_file, b"weights").unwrap();
        std::fs::write(&kept_file, b"weights").unwrap();

        record_bench(&mut report, &mut tested, &losing, "feed", false, dir.path());
        record_bench(&mut report, &mut tested, &kept, "feed", true, dir.path());

        assert!(!losing_file.exists(), "a losing bench deletes its file");
        assert!(kept_file.exists(), "a retained bench keeps its file");
        assert!(tested.has("test", "Q4_K_M"), "the losing bench verdict is recorded");
        assert!(tested.has("test", "Q8_0"), "the retained bench verdict is recorded");
    }

    /// A dangling normalizer link is replaced, never treated as present: a
    /// stale link would make every with-normalizer bench fail for a reason
    /// the candidate did not cause.
    #[test]
    fn a_dangling_normalizer_link_is_replaced() {
        let models = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let config = Config::default();
        let normalizer = config.normalizer.clone().expect("the default config has a normalizer");
        let source = models.path().join(&normalizer.file);
        std::fs::write(&source, b"weights").unwrap();
        // A link at the same name pointing at nothing.
        let dest = cache.path().join(&normalizer.file);
        std::os::unix::fs::symlink(models.path().join("missing.gguf"), &dest).unwrap();
        assert!(!dest.exists(), "the pre-created link dangles");

        let live =
            LiveRoles { models: Vec::new(), config, models_dir: models.path().to_path_buf() };
        link_live_normalizer(&live, cache.path()).unwrap();

        assert!(dest.exists(), "the dangling link is replaced by one that resolves");
        assert_eq!(std::fs::read_link(&dest).unwrap(), source, "the link points at the live file");
    }
}
