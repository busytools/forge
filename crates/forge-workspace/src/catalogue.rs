//! The dictation model catalogue: the feed's check and the models read.
//!
//! The feed itself is `forge-dictate`'s; this module folds it into what the
//! models read draws.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use forge_dictate::catalogue::{Catalogue, CatalogueEntry};
use forge_dictate::{ModelFacts, ModelSpec};

use crate::dictate::{DictateModelState, DictateRole, DictateSnapshot};

/// A fetched feed older than this refreshes at boot. Upstream's cadence is
/// weeks, so a day is what keeps a restart from being the only way a new
/// variant is ever seen, while a boot nobody asked for a download stays
/// off the network.
pub(crate) const REFRESH_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The quants a row's download size prefers, most preferred first: the Q4
/// build is what a dictation machine runs, and the chain after it keeps a
/// row that ships no Q4 sized rather than sizeless.
pub(crate) use forge_dictate::catalogue::PREFERRED_DOWNLOADS;

/// Everything the models read draws, in one read.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DictateModelsSnapshot {
    /// Whether `[dictate] enabled` is set. Carried rather than inferred
    /// from an empty `in_use`: `[dictate] enabled` unset with `[tts]` off
    /// empties it, and a switched-off section still carries the speaking
    /// row.
    pub enabled: bool,
    /// Where the dictation models land.
    pub models_dir: Option<PathBuf>,
    /// The speaking role's own read.
    pub speaking: crate::tts::SpeakingStatus,
    /// The models forge is configured to run, pins and live state.
    pub in_use: Vec<InUseModel>,
}

/// What the last catalogue check did.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CatalogueCheck {
    /// Nothing has fetched on this machine.
    Never,
    /// A fetch is in flight.
    Checking,
    /// The last fetch answered. `at` is when it ran, RFC 3339.
    Fresh {
        at: String,
        /// The upstream release the feed stood at, when it answered.
        release: Option<String>,
        /// How many listed documents did not become entries.
        skipped: usize,
    },
    /// The last fetch failed. The rows, when there are any, are the
    /// last-known feed; nothing in use changed.
    Unreachable { error: String },
}

/// One model forge runs, as the models read's in-use rows draw it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InUseModel {
    pub role: DictateRole,
    pub file: String,
    pub size: u64,
    /// The digest the spec declares, or `None` for a dictation role
    /// resolved from its installed record (which keeps no digest even where
    /// the feed publishes one) or for a feed-resolved file with no
    /// published digest: nothing may print a digest for one.
    pub sha256: Option<String>,
    /// The preflight snapshot's own state: pending through ready.
    pub state: DictateModelState,
    /// The facts the spec declares.
    pub facts: ModelFacts,
    /// The feed's entry for this file, when it carries one.
    pub catalogue: Option<CatalogueJoin>,
    /// Where this role's model came from: the config key or the compiled
    /// pin.
    pub from: crate::install::ActiveFrom,
}

/// What the feed says about a file the pin names.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CatalogueJoin {
    pub variant: String,
    pub display_name: String,
    /// The feed's own byte length for the file. Differing from the pin's
    /// is the feed saying the file was rebuilt.
    pub size_bytes: u64,
    pub streaming: bool,
    pub languages: Vec<String>,
    pub speed: Option<SpeedFact>,
}

/// One measured speed row, as the page's speed line draws it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpeedFact {
    pub machine: String,
    pub backend: String,
    pub quant: String,
    pub xrt_wall: f64,
}

/// The speed row the entry's best wall-clock number came from.
fn speed_fact(entry: &CatalogueEntry) -> Option<SpeedFact> {
    let row = entry.m4_metal_speed_row()?;
    Some(SpeedFact {
        machine: row.machine.clone(),
        backend: row.backend.clone(),
        quant: row.quant.clone(),
        xrt_wall: row.xrt_wall?,
    })
}

/// The feed's entry for a pinned file, joined by file name - the one
/// thing the pin and the feed share.
pub(crate) fn join_for(entries: &[CatalogueEntry], spec: &ModelSpec) -> Option<CatalogueJoin> {
    let entry = entry_for(entries, spec)?;
    let download = entry.download_for(&spec.file)?;
    Some(CatalogueJoin {
        variant: entry.variant.clone(),
        display_name: entry.display_name.clone(),
        size_bytes: download.size_bytes,
        streaming: entry.streaming(),
        languages: entry.languages.clone(),
        speed: speed_fact(entry),
    })
}

fn entry_for<'e>(entries: &'e [CatalogueEntry], spec: &ModelSpec) -> Option<&'e CatalogueEntry> {
    entries.iter().find(|entry| entry.download_for(&spec.file).is_some())
}

/// The IN USE rows: the model's declaration, the preflight state, the
/// feed's entry when there is one, and where the choice came from.
pub(crate) fn in_use(
    entries: &[CatalogueEntry],
    active: &[(DictateRole, crate::install::ActiveModel)],
    states: &DictateSnapshot,
) -> Vec<InUseModel> {
    active
        .iter()
        .map(|(role, model)| {
            let spec = &model.spec;
            let state = states
                .models
                .iter()
                .find(|row| row.file == spec.file)
                .map_or(DictateModelState::Pending, |row| row.state.clone());
            InUseModel {
                role: *role,
                file: spec.file.clone(),
                size: spec.size,
                sha256: spec.sha256.clone(),
                state,
                facts: spec.facts.clone(),
                catalogue: join_for(entries, spec),
                from: model.from.clone(),
            }
        })
        .collect()
}

/// Whether a feed is old enough to fetch again: no feed at all, one
/// stamped older than [`REFRESH_AFTER`], or one whose stamp this build
/// cannot read - acting on an unreadable stamp beats trusting it.
pub(crate) fn refresh_is_due(catalogue: Option<&Catalogue>, now: SystemTime) -> bool {
    let Some(catalogue) = catalogue else {
        return true;
    };
    let Ok(at) = time::OffsetDateTime::parse(
        &catalogue.fetched_at,
        &time::format_description::well_known::Rfc3339,
    ) else {
        return true;
    };
    now.duration_since(SystemTime::from(at)).map_or(true, |age| age >= REFRESH_AFTER)
}

/// The live catalogue state: the last fetched feed and what the last
/// check did.
pub(crate) struct CatalogueState {
    pub(crate) check: CatalogueCheck,
    /// The last-known feed: from the cache at boot, replaced by each
    /// successful fetch, and left standing by a failed one.
    pub(crate) catalogue: Option<Catalogue>,
}

impl Default for CatalogueState {
    fn default() -> Self {
        Self { check: CatalogueCheck::Never, catalogue: None }
    }
}

impl crate::Workspace {
    /// Everything the models read draws.
    pub fn dictate_models(&self) -> DictateModelsSnapshot {
        let config = self.config_arc();
        let settings = &config.dictate;
        let active = self.active_models();
        let preflight = self.dictate.state.snapshot.lock().clone();
        let state = self.dictate_catalogue.lock();
        let entries: &[CatalogueEntry] =
            state.catalogue.as_ref().map_or(&[], |catalogue| catalogue.entries.as_slice());
        // One read, used by both halves of the snapshot: two calls could see
        // different install states and draw an in-use row that disagrees
        // with the speaking block beside it.
        let view = self.voices();
        let speaking = crate::tts::SpeakingStatus {
            enabled: view.enabled,
            models_dir: view.models_dir.clone(),
            voices: view.voices.clone(),
            voice: view.voice.clone().unwrap_or_else(|| forge_tts::DEFAULT_VOICE.to_owned()),
        };
        let mut in_use =
            if settings.enabled { in_use(entries, &active, &preflight) } else { Vec::new() };
        if self.voice_enabled() {
            let variant = crate::tts::SpeakingVariant::named(&view.active.variant)
                .unwrap_or_else(crate::tts::SpeakingVariant::pinned);
            let install = self.speaking_install(&view.active.variant);
            let (size, sha256) = install.as_ref().map_or_else(
                || (variant.size, Some(variant.sha256.to_owned())),
                |row| (row.model_size, Some(row.model_sha256.clone())),
            );
            let from = match view.from {
                crate::tts::SpeakingFrom::Config => crate::install::ActiveFrom::Config {
                    key: "speaking_model".to_owned(),
                    variant: variant.variant.to_owned(),
                },
                crate::tts::SpeakingFrom::Pin => crate::install::ActiveFrom::Pin,
            };
            for row in &view.snapshot.models {
                in_use.push(InUseModel {
                    role: row.role,
                    file: row.file.clone(),
                    size,
                    sha256: sha256.clone(),
                    state: row.state.clone(),
                    facts: variant.spec().facts,
                    catalogue: None,
                    from: from.clone(),
                });
            }
        }

        DictateModelsSnapshot {
            enabled: settings.enabled,
            models_dir: settings.models_dir(),
            speaking,
            in_use,
        }
    }

    /// Load the cached feed, then fetch a fresh one when it is due. One
    /// task per forge run, started beside the dictation preflight; a
    /// no-op unless `[dictate] enabled` is set.
    ///
    /// The cache read is synchronous - one small file on the boot path -
    /// and the fetch never is: it is what the state's `CatalogueCheck`
    /// reports on.
    pub fn start_dictate_catalogue(self: &std::sync::Arc<Self>) {
        if !self.config_arc().dictate.enabled {
            return;
        }
        match self.catalogue_dir() {
            None => {
                self.spawn_catalogue_refresh();
            }
            Some(dir) => match forge_dictate::catalogue::read_catalogue_cache(&dir) {
                Ok(Some(catalogue)) => {
                    let due = refresh_is_due(Some(&catalogue), SystemTime::now());
                    // The check state comes off the cache too: the last
                    // check is the one that fetched it, even across a
                    // restart that has not fetched yet.
                    {
                        let mut state = self.dictate_catalogue.lock();
                        state.check = CatalogueCheck::Fresh {
                            at: catalogue.fetched_at.clone(),
                            release: catalogue.release.clone(),
                            skipped: catalogue.skipped,
                        };
                        state.catalogue = Some(catalogue);
                    }
                    if due {
                        self.spawn_catalogue_refresh();
                    }
                }
                Ok(None) => {
                    self.spawn_catalogue_refresh();
                }
                // A cache this build cannot read is a cache it does not
                // have; the record says why, so a corrupt file is not
                // indistinguishable from none and does not repeat
                // silently every boot.
                Err(error) => {
                    tracing::warn!(
                        event_name = "dictate_catalogue_cache_unreadable",
                        %error,
                        "the cached catalogue could not be read; fetching a fresh one"
                    );
                    self.spawn_catalogue_refresh();
                }
            },
        }
    }

    /// Fetch the feed off the runtime, land it, and push the re-read
    /// view. A check already in flight is left alone, deciding that under
    /// the same lock take that moves the state to [`CatalogueCheck::Checking`]:
    /// the guard stops a second refresh spawned by this path. The boot
    /// preflight's config-key feed lookup (`resolve_variant` ->
    /// `catalogue_entry_for` -> `fetch_catalogue_once`) fetches on its own
    /// and does not consult it.
    fn spawn_catalogue_refresh(self: &std::sync::Arc<Self>) {
        {
            let mut state = self.dictate_catalogue.lock();
            if matches!(state.check, CatalogueCheck::Checking) {
                return;
            }
            state.check = CatalogueCheck::Checking;
        }
        let this = std::sync::Arc::clone(self);
        tokio::spawn(async move {
            let _ = this.fetch_catalogue_once().await;
            let models = this.dictate_models();
            let _ =
                this.update_sender().send(crate::SessionUpdate::DictateModelsChanged { models });
        });
    }

    /// Fetch the feed once and land it: the freshness line, the rows and
    /// the cache. Answers the catalogue, or the error the fetch failed
    /// with; the last-known feed stands either way.
    ///
    /// Shared by the background check and the active-model resolution,
    /// which needs the feed's entry for a config key's variant.
    pub(crate) async fn fetch_catalogue_once(
        &self,
    ) -> Result<forge_dictate::catalogue::Catalogue, forge_dictate::Error> {
        let source = self.catalogue_source();
        let cleanup = self.cleanup_source();
        let fetched = tokio::task::spawn_blocking(move || {
            let mut catalogue = forge_dictate::catalogue::fetch_catalogue(&source)?;
            // **The cleanup feed is a second source, and its failure is its
            // own.** The speech feed landing is the check; a cleanup fetch
            // that could not be read costs its rows, not the check, and the
            // candidates the last fetch left stand.
            match forge_dictate::cleanup::fetch_cleanup(&cleanup) {
                Ok(mut entries) => {
                    catalogue.entries.append(&mut entries);
                    Ok::<_, forge_dictate::Error>((catalogue, true))
                }
                Err(error) => {
                    tracing::warn!(
                        event_name = "dictate_cleanup_feed_failed",
                        %error,
                        "the cleanup feed could not be read; the candidates the last fetch left stand"
                    );
                    Ok((catalogue, false))
                }
            }
        })
        .await;
        let outcome = fetched
            .unwrap_or_else(|join| {
                Err(forge_dictate::Error::Catalogue { message: join.to_string() })
            })
            .map(|(mut catalogue, cleanup_ok)| {
                if !cleanup_ok {
                    let previous: Vec<forge_dictate::catalogue::CatalogueEntry> = self
                        .dictate_catalogue
                        .lock()
                        .catalogue
                        .as_ref()
                        .map(|held| {
                            held.entries
                                .iter()
                                .filter(|entry| {
                                    entry.kind == forge_dictate::catalogue::EntryKind::Normalizer
                                })
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    catalogue.entries.splice(0..0, previous);
                }
                catalogue
            });

        match outcome {
            Ok(catalogue) => {
                if let Some(dir) = self.catalogue_dir()
                    && let Err(error) =
                        forge_dictate::catalogue::write_catalogue_cache(&dir, &catalogue)
                {
                    tracing::warn!(
                        event_name = "dictate_catalogue_cache_write_failed",
                        %error,
                        "the fetched catalogue was not cached; the next boot fetches it again"
                    );
                }
                let mut state = self.dictate_catalogue.lock();
                state.check = CatalogueCheck::Fresh {
                    at: catalogue.fetched_at.clone(),
                    release: catalogue.release.clone(),
                    skipped: catalogue.skipped,
                };
                state.catalogue = Some(catalogue.clone());
                Ok(catalogue)
            }
            // The rows the last fetch left stand, and nothing in use
            // changed: a failed check costs the freshness line, not
            // the feed.
            Err(error) => {
                tracing::warn!(
                    event_name = "dictate_catalogue_check_failed",
                    %error,
                    "the catalogue check failed; the last-known feed stands"
                );
                self.dictate_catalogue.lock().check =
                    CatalogueCheck::Unreachable { error: error.to_string() };
                Err(error)
            }
        }
    }

    /// Where the feed is fetched from. Test builds can point this at a
    /// loopback server; production always takes the real one.
    pub(crate) fn catalogue_source(&self) -> forge_dictate::catalogue::CatalogueSource {
        #[cfg(any(test, feature = "testing"))]
        if let Some(source) = self.test_catalogue_source.lock().clone() {
            return source;
        }
        forge_dictate::catalogue::CatalogueSource::default()
    }

    /// Where the cleanup feed is fetched from, on the same terms - and a test
    /// serving the speech feed serves this one from the same loopback, so a
    /// check in a test reads one server rather than reaching the Hub.
    pub(crate) fn cleanup_source(&self) -> forge_dictate::cleanup::CleanupSource {
        #[cfg(any(test, feature = "testing"))]
        if let Some(source) = self.test_cleanup_source.lock().clone() {
            return source;
        }
        #[cfg(any(test, feature = "testing"))]
        if let Some(base) = self.test_catalogue_source.lock().clone() {
            return forge_dictate::cleanup::CleanupSource {
                listing: format!("{}cleanup?filter=", base.entry_base),
                listing_tail: "&filter=gguf".to_owned(),
                tags: vec!["text-normalization".to_owned()],
                blobs_base: format!("{}blobs/", base.entry_base),
                files_base: format!("{}files/", base.entry_base),
            };
        }
        forge_dictate::cleanup::CleanupSource::default()
    }

    /// Where the fetched feed is cached: the workspace's own app-support
    /// base (re-resolving the machine dir here would let a test's fetch
    /// write into the real tree), or a test's own override.
    fn catalogue_dir(&self) -> Option<PathBuf> {
        #[cfg(any(test, feature = "testing"))]
        if let Some(dir) = self.test_catalogue_dir.lock().clone() {
            return Some(dir);
        }
        if let Some(base) = &self.app_support {
            Some(base.join("dictate-catalogue"))
        } else {
            tracing::warn!(
                event_name = "dictate_catalogue_dir_unresolved",
                "no app-support base was resolved at boot: the fetched catalogue is not cached"
            );
            None
        }
    }
}

#[cfg(test)]
pub(crate) mod tests_catalogue_view {
    use super::*;
    use crate::dictate::{DictateModel, DictateModelState, DictateRole, DictateSnapshot};
    use forge_dictate::catalogue::parse_entry;

    /// A synthetic feed entry carrying every row a join reads, with the
    /// download length and licence a test needs.
    ///
    /// `pub(crate)` so the install tests build their entries with the same
    /// spelling rather than a second one.
    pub(crate) fn entry_under(
        variant: &str,
        languages: &str,
        speed: f64,
        wer: f64,
        size_bytes: u64,
        spdx: &str,
        display: &str,
    ) -> forge_dictate::catalogue::CatalogueEntry {
        parse_entry(&format!(
            r#"{{
              "schema": "transcribe-catalog-v1",
              "variant": "{variant}",
              "display_name": "{variant}",
              "params": 1000000,
              "license": {{"spdx": "{spdx}", "display": "{display}"}},
              "languages": {languages},
              "downloads": [
                {{"quant": "F16", "filename": "{variant}-F16.gguf", "size_bytes": 200}},
                {{"quant": "Q4_K_M", "filename": "{variant}-Q4_K_M.gguf", "size_bytes": {size_bytes}}}
              ],
              "speed_benchmarks": [
                {{"machine": "m4-max", "backend": "metal", "quant": "Q8_0", "xrt_wall": {speed}}}
              ],
              "accuracy_benchmarks": [
                {{"dataset": "fleurs", "split": "test", "language": "en", "quant": "Q8_0", "err_pct": {wer}}}
              ]
            }}"#
        ))
        .expect("the synthetic entry parses")
    }

    /// The spec that joins `entry_under("in-use", ..)`: the file name is
    /// the join and the length is its witness, so both are the synthetic
    /// entry's own.
    fn in_use_spec() -> forge_dictate::ModelSpec {
        let mut spec = forge_dictate::ModelSpec::cohere_transcribe_q4_k_m();
        spec.file = "in-use-Q4_K_M.gguf".to_owned();
        spec.size = 100;
        spec
    }

    /// One role's compiled pin, as the active list spells it: what a role
    /// with no config key runs.
    fn active_pin(
        role: DictateRole,
        spec: forge_dictate::ModelSpec,
    ) -> (DictateRole, crate::install::ActiveModel) {
        (role, crate::install::ActiveModel { role, spec, from: crate::install::ActiveFrom::Pin })
    }

    /// The IN USE row: declared facts off the pin, the state off the
    /// preflight snapshot, the feed's facts off the join.
    #[test]
    fn in_use_facts_come_from_the_pin_the_state_and_the_join() {
        // The feed's own length differs from the pin's on purpose: which
        // side each number came from is the assertion.
        let entries = vec![entry_under("in-use", r#"["en", "fr"]"#, 72.9, 5.08, 200, "mit", "MIT")];
        let states = DictateSnapshot {
            models: vec![DictateModel {
                role: DictateRole::Transcribing,
                file: "in-use-Q4_K_M.gguf".to_owned(),
                state: DictateModelState::Ready,
            }],
            failure: None,
        };

        let rows =
            in_use(&entries, &[active_pin(DictateRole::Transcribing, in_use_spec())], &states);

        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            row.state,
            DictateModelState::Ready,
            "the page's loaded chip is the preflight snapshot's own state"
        );
        assert_eq!(row.facts.quant.as_deref(), Some("Q4_K_M"), "declared facts come off the pin");
        assert_eq!(row.size, 100, "the pin's own byte length");
        let join = row.catalogue.as_ref().expect("the file joins its catalogue entry");
        assert_eq!(join.variant, "in-use");
        assert_eq!(join.size_bytes, 200, "the feed's own size for the file, as a witness");
        assert_eq!(join.languages, ["en", "fr"]);
        assert_eq!(join.speed.as_ref().map(|speed| speed.xrt_wall), Some(72.9));
    }

    /// A model the feed does not carry still crosses whole.
    #[test]
    fn a_model_in_no_catalogue_entry_still_crosses_whole() {
        let rows = in_use(
            &[],
            &[active_pin(DictateRole::Normalization, forge_dictate::ModelSpec::s1_mini_f16())],
            &DictateSnapshot::default(),
        );

        assert_eq!(rows.len(), 1);
        assert!(rows[0].catalogue.is_none(), "the normalizer is in no feed; the pin carries it");
        assert_eq!(
            rows[0].state,
            DictateModelState::Pending,
            "no preflight row yet is pending, not missing"
        );
    }

    /// A feed older than a day refreshes at boot; a stamp this build
    /// cannot read is due too, because acting on it beats trusting it.
    #[test]
    fn a_feed_older_than_a_day_is_due_for_a_refresh() {
        let now = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_791_244_800);
        let stamp = |age: std::time::Duration| {
            let at = now - age;
            time::OffsetDateTime::from(at)
                .format(&time::format_description::well_known::Rfc3339)
                .expect("a stamp formats")
        };
        let feed = |fetched_at: String| forge_dictate::catalogue::Catalogue {
            fetched_at,
            release: None,
            entries: Vec::new(),
            skipped: 0,
        };

        assert!(refresh_is_due(None, now), "a machine that never fetched is due");
        assert!(
            !refresh_is_due(Some(&feed(stamp(std::time::Duration::from_secs(3600)))), now),
            "an hour old is not due"
        );
        assert!(
            refresh_is_due(Some(&feed(stamp(std::time::Duration::from_secs(25 * 3600)))), now),
            "past a day is due"
        );
        assert!(
            refresh_is_due(Some(&feed("whenever".to_owned())), now),
            "a stamp this build cannot read is due, not trusted"
        );
    }

    // ---- the workspace's own check path ----

    use crate::{SessionUpdate, Workspace};
    use forge_dictate::catalogue::{
        Catalogue, CatalogueSource, read_catalogue_cache, write_catalogue_cache,
    };
    use std::sync::Arc;

    /// A stub whose `[dictate]` section is on, with the models directory
    /// a tempdir so nothing touches the real cache.
    ///
    /// `pub(crate)` for the install tests, which drive the same stub and
    /// the same loopback server rather than carrying a second copy.
    pub(crate) fn enabled_stub()
    -> (Arc<Workspace>, tokio::sync::mpsc::UnboundedReceiver<crate::SeatUpdate>, tempfile::TempDir)
    {
        let config_dir = tempfile::tempdir().expect("a config dir");
        let models = tempfile::tempdir().expect("a models dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.dictate.enabled = true;
        config.dictate.models_dir = Some(models.path().to_string_lossy().into_owned());
        let (ws, updates) =
            Workspace::testing_stub_with_config(config_dir.path().to_path_buf(), config)
                .expect("the stub builds");
        (ws, updates, models)
    }

    /// Loopback HTTP/1.1 server answering fixed paths, one request per
    /// connection. Anything unrouted answers 404.
    pub(crate) fn serve(routes: Vec<(&'static str, u16, Vec<u8>)>) -> String {
        serve_with(|_| {
            routes
                .into_iter()
                .map(|(route, status, body)| (route.to_owned(), status, body))
                .collect()
        })
    }

    /// [`serve`] with the routes built from the bound address, for a body
    /// that must carry the URL it is served from: an install's doc table
    /// points its download links back at this same loopback.
    pub(crate) fn serve_with(
        routes_for: impl FnOnce(&str) -> Vec<(String, u16, Vec<u8>)>,
    ) -> String {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let base = format!("http://{}", listener.local_addr().expect("the bound address"));
        let routes = routes_for(&base);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().expect("a clone"));
                let mut request = String::new();
                if reader.read_line(&mut request).is_err() {
                    continue;
                }
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let (status, body) = match routes.iter().find(|(route, _, _)| route == &path) {
                    Some((_, status, body)) => (*status, body.clone()),
                    None => (404, Vec::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        base
    }

    pub(crate) fn source(base: &str) -> CatalogueSource {
        CatalogueSource {
            listing: format!("{base}/catalog"),
            entry_base: format!("{base}/catalog/"),
            release: format!("{base}/release"),
            doc_base: format!("{base}/docs/"),
            repo_base: format!("{base}/repos/"),
        }
    }

    /// One parseable entry, shaped like the feed's own documents.
    pub(crate) fn feed_entry() -> Vec<u8> {
        br#"{"schema": "transcribe-catalog-v1", "variant": "one", "languages": ["en"],
             "downloads": [{"quant": "Q4_K_M", "filename": "one-Q4_K_M.gguf", "size_bytes": 100}],
             "speed_benchmarks": [{"machine": "m4-max", "backend": "metal", "quant": "Q8_0", "xrt_wall": 100.0}],
             "accuracy_benchmarks": [{"dataset": "fleurs", "split": "test", "language": "en", "quant": "Q8_0", "err_pct": 4.0}]}"#
            .to_vec()
    }

    pub(crate) fn listing() -> Vec<u8> {
        br#"[{"name": "one.json", "type": "file"}]"#.to_vec()
    }

    /// Before any feed, the models read still carries the pins and the
    /// preflight state - and nothing invented for the parts a feed would
    /// answer.
    #[test]
    fn the_read_answers_the_pins_before_any_catalogue() {
        let (ws, _updates, _models) = enabled_stub();

        let view = ws.dictate_models();

        assert!(view.enabled);
        assert_eq!(view.in_use.len(), 2, "both pinned models cross");
        assert_eq!(
            view.in_use[0].state,
            crate::dictate::DictateModelState::Pending,
            "preflight has not got there yet"
        );
        assert!(view.in_use[0].catalogue.is_none(), "no feed, no join");
        assert!(!view.speaking.enabled, "tts is off in this stub");
        assert!(matches!(ws.dictate_catalogue.lock().check, CatalogueCheck::Never));
    }

    /// With `[dictate]` off and `[tts]` off the read carries no models in use
    /// and no speaking role, whatever the catalogue cache holds.
    ///
    /// The stub starts with `[dictate]` on, so the active set holds the pins
    /// and the cached feed carries an entry for the transcribing pin;
    /// switching the running config off is what empties `in_use`, so removing
    /// that gate reddens this. The speaking role is off because `[tts]` is
    /// off in the stub, not because `[dictate]` is off.
    #[test]
    fn a_disabled_dictation_reads_no_models() {
        let (ws, _updates, _models) = enabled_stub();
        ws.dictate_catalogue.lock().catalogue = Some(Catalogue {
            fetched_at: "2026-10-06T00:00:00Z".to_owned(),
            release: None,
            entries: vec![entry_under(
                "cohere-transcribe-03-2026",
                r#"["en"]"#,
                72.9,
                5.08,
                1_558_162_944,
                "apache-2.0",
                "Apache-2.0",
            )],
            skipped: 0,
        });
        assert!(
            !ws.active_models().is_empty(),
            "premise: the fixture started with the pins active"
        );

        // The running config is saved with `[dictate]` off; the active set
        // stays seeded, so only the read's gate can empty the in-use rows.
        let mut saved = crate::config::LoadedConfig::empty_for_test();
        saved.dictate = ws.config_arc().dictate.clone();
        saved.dictate.enabled = false;
        *ws.config.write() = std::sync::Arc::new(saved);

        let view = ws.dictate_models();

        assert!(!view.enabled);
        assert!(view.in_use.is_empty(), "the enabled gate empties in_use despite the seeded pins");
        assert!(!view.speaking.enabled, "the speaking role is off because `[tts]` is off");
    }

    /// **The cache dir threads the workspace's own app-support base, never
    /// the machine's**: a test's fetch once cached into the real
    /// app-support tree.
    #[test]
    fn the_cache_dir_threads_the_workspaces_app_support_base() {
        let config_dir = tempfile::tempdir().expect("a config dir");
        let models = tempfile::tempdir().expect("a models dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.dictate.enabled = true;
        config.dictate.models_dir = Some(models.path().to_string_lossy().into_owned());
        let (ws, _updates) =
            Workspace::testing_stub_with_config(config_dir.path().to_path_buf(), config)
                .expect("the stub builds");

        assert_eq!(
            ws.catalogue_dir(),
            Some(config_dir.path().join("app-support").join("dictate-catalogue")),
            "the cache dir is derived from the workspace's injected app-support base"
        );
        assert_ne!(
            ws.catalogue_dir(),
            forge_sdk::app_support_dir().ok().map(|dir| dir.join("dictate-catalogue")),
            "and never from the machine's real app-support dir"
        );
    }

    /// A boot with a fresh cache reads the feed and does not fetch; a
    /// stale one fetches in the background.
    #[test]
    fn a_boot_reads_a_fresh_cache_and_does_not_fetch() {
        let (ws, _updates, _models) = enabled_stub();
        let dir = tempfile::tempdir().expect("a cache dir");
        *ws.test_catalogue_dir.lock() = Some(dir.path().to_path_buf());
        let now = std::time::SystemTime::now();
        let cached = Catalogue {
            fetched_at: time::OffsetDateTime::from(now)
                .format(&time::format_description::well_known::Rfc3339)
                .expect("a stamp"),
            release: Some("v0.3.1".to_owned()),
            entries: vec![
                parse_entry(&String::from_utf8(feed_entry()).expect("utf-8")).expect("parse"),
            ],
            skipped: 0,
        };
        write_catalogue_cache(dir.path(), &cached).expect("the cache writes");

        ws.start_dictate_catalogue();

        {
            let state = ws.dictate_catalogue.lock();
            assert_eq!(
                state.catalogue.as_ref().map(|catalogue| catalogue.entries.len()),
                Some(1),
                "the cached feed reads before any fetch lands"
            );
            assert!(
                matches!(&state.check, CatalogueCheck::Fresh { release, .. } if release.as_deref() == Some("v0.3.1")),
                "the freshness state is the last check that fetched this cache, got {:?}",
                state.check
            );
        }
        let view = ws.dictate_models();
        assert_eq!(view.in_use.len(), 2, "the pins still cross");
    }

    /// The boot refresh path: fetch, land the feed in the state, cache it,
    /// and push the re-read view to a subscriber.
    #[tokio::test]
    async fn a_boot_refresh_lands_the_feed_and_pushes_the_view() {
        let (ws, mut updates, _models) = enabled_stub();
        let dir = tempfile::tempdir().expect("a cache dir");
        *ws.test_catalogue_dir.lock() = Some(dir.path().to_path_buf());
        let base = serve(vec![
            ("/catalog", 200, listing()),
            ("/catalog/one.json", 200, feed_entry()),
            ("/release", 200, br#"{"tag_name": "v0.3.1"}"#.to_vec()),
        ]);
        *ws.test_catalogue_source.lock() = Some(source(&base));

        ws.start_dictate_catalogue();

        let landed = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                match updates
                    .recv()
                    .await
                    .map(|frame| std::sync::Arc::unwrap_or_clone(frame.update))
                {
                    Some(SessionUpdate::DictateModelsChanged { models }) => break models,
                    Some(_) => {}
                    None => panic!("the subscription must stay attached"),
                }
            }
        })
        .await
        .expect("the check must land inside fifteen seconds");

        assert_eq!(landed.in_use.len(), 2, "the pushed read carries the pins");
        {
            let state = ws.dictate_catalogue.lock();
            let CatalogueCheck::Fresh { release, skipped, .. } = &state.check else {
                panic!("a landed check is fresh, got {:?}", state.check)
            };
            assert_eq!(release.as_deref(), Some("v0.3.1"));
            assert_eq!(*skipped, 0);
            drop(state);
        }
        assert_eq!(
            read_catalogue_cache(dir.path()).expect("the cache reads").map(|c| c.entries.len()),
            Some(1),
            "the fetched feed is cached for the next boot"
        );
    }

    /// **The cleanup feed's own path runs in CI.** Its listing is fetched per
    /// tag and merged, its blobs answer each file's size and digest, and the
    /// rows carry both - a path until now only the ignored live reporter
    /// exercised, so a broken merge or a dropped digest was invisible here.
    #[tokio::test]
    async fn a_check_lands_the_cleanup_feed_too() {
        let (ws, _updates, _models) = enabled_stub();
        let cleanup = br#"[{"id": "owner/norm-a", "downloads": 5000,
            "pipeline_tag": "text-generation", "library_name": "gguf",
            "tags": ["gguf", "text-generation", "text-normalization", "en",
                     "base_model:owner/norm-base"]}]"#;
        let blobs = br#"{"siblings": [{"rfilename": "norm-a-Q4_K_M.gguf", "size": 300000000,
            "lfs": {"sha256": "abababab"}}],
            "gguf": {"architecture": "qwen2"}}"#;
        let base = serve(vec![
            ("/catalog", 200, listing()),
            ("/catalog/one.json", 200, feed_entry()),
            ("/release", 200, br#"{"tag_name": "v0.3.1"}"#.to_vec()),
            ("/catalog/cleanup?filter=text-normalization&filter=gguf", 200, cleanup.to_vec()),
            ("/catalog/blobs/owner/norm-a?blobs=true", 200, blobs.to_vec()),
        ]);
        *ws.test_catalogue_source.lock() = Some(source(&base));

        let landed = ws.fetch_catalogue_once().await.expect("both feeds land");
        let cleanup_rows: Vec<_> = landed
            .entries
            .iter()
            .filter(|entry| entry.kind == forge_dictate::catalogue::EntryKind::Normalizer)
            .collect();
        assert_eq!(cleanup_rows.len(), 1, "the cleanup listing lands its row");
        let row = cleanup_rows[0];
        assert_eq!(row.variant, "owner/norm-a");
        assert_eq!(row.downloads.len(), 1, "the blobs answer the file");
        assert_eq!(row.downloads[0].quant, "Q4_K_M");
        assert_eq!(row.downloads[0].size_bytes, 300_000_000);
        assert_eq!(
            row.downloads[0].sha256.as_deref(),
            Some("abababab"),
            "the blobs' digest rides the download, which is what an install verifies"
        );
        assert!(
            row.params.is_none(),
            "a Hub entry counts no parameters; the row must not invent one"
        );

        // And the speech feed's own row stands beside it: one catalogue, two
        // kinds, one read.
        assert!(
            landed
                .entries
                .iter()
                .any(|entry| entry.kind == forge_dictate::catalogue::EntryKind::Asr),
            "the speech feed's rows land in the same read"
        );
    }
}
