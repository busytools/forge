//! Installing a speaking model, and resolving which model each role runs:
//! the Hub's revision and blobs for a speaking install, the record of what
//! arrived, the config-key / compiled-pin order an active model comes from,
//! and the feed's own download link for a config key naming a variant no
//! install recorded.
//!
//! **A download is checked against whatever the entry declares: its byte
//! length always, and its digest when it carries one.** The Hub's blobs
//! publish a sha256, and the fetch verifies it once, at install - the
//! record does not keep it, and nothing here may call a file verified.

#[cfg(any(test, feature = "testing"))]
use std::path::Path;
use std::sync::Arc;

use forge_dictate::catalogue::{CatalogueEntry, CatalogueSource, Download, EntryKind};
use forge_dictate::{ModelFacts, ModelSpec};
use serde::{Deserialize, Serialize};

use crate::catalogue::PREFERRED_DOWNLOADS;
use crate::dictate::{DictateRole, DictateSettings};
use crate::{DispatchError, SessionUpdate, Workspace};

/// Where a speaking install is. The speaking row maps it onto the
/// `DictateModelState` the page draws.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) enum InstallState {
    #[default]
    Idle,
    /// `file` is named as soon as the doc says which file this is, so the
    /// speaking row names what is being fetched rather than a blank bar.
    Downloading {
        file: String,
        got: u64,
        total: u64,
    },
    Failed {
        file: String,
        reason: String,
    },
}

/// One model this machine has downloaded from the feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstalledModel {
    /// The feed's own verb for the model, which is what a config key names.
    pub variant: String,
    pub file: String,
    /// The doc's own URL, kept so a reader can see where the bytes came from.
    pub url: String,
    pub size: u64,
    /// The facts the entry declares, kept so a resolution off this record
    /// can build the same spec the install did without the feed.
    pub facts: ModelFacts,
    /// RFC 3339.
    pub at: String,
}

// The resolution types moved with the subsystem into `forge-dictate`; they
// are re-exported here so the install and catalogue paths keep reading them
// as `crate::install::{ActiveFrom, ActiveModel}`.
pub use crate::dictate::{ActiveFrom, ActiveModel};

/// The config key that names one role's model.
fn key_for_role(role: DictateRole) -> Option<&'static str> {
    match role {
        DictateRole::Transcribing => Some("transcribe_model"),
        DictateRole::Normalization => Some("cleanup_model"),
        DictateRole::Speaking => Some("speaking_model"),
    }
}

/// The spec an installed record names. The record keeps no digest, so the
/// size is the identity a loader can check.
fn spec_from_record(installed: &InstalledModel) -> ModelSpec {
    ModelSpec {
        file: installed.file.clone(),
        url: installed.url.clone(),
        size: installed.size,
        sha256: None,
        facts: installed.facts.clone(),
    }
}

/// What resolving one role answers: a model, or the feed lookup a config key
/// needs. Public so the offline bench in `forge-dictate-bench` can match it.
pub enum RoleResolution {
    Chosen(ActiveModel),
    /// A config key names a variant no install on this machine recorded, so
    /// only the feed can turn it into a spec.
    NeedsFeed {
        key: String,
        variant: String,
    },
}

/// One role's model, from the config key when set, else the compiled pin.
///
/// The rows are passed in rather than read here, because the boot reads them
/// from the store this process owns and a bench reads a copy of one it does
/// not; both then answer the role the same way. The offline bench in
/// `forge-dictate-bench` resolves through this function, so a bench measures
/// what the boot would run.
pub fn resolve_role(
    role: DictateRole,
    pin: ModelSpec,
    configured: Option<&str>,
    installed: &[InstalledModel],
) -> RoleResolution {
    // A config key names the model the role runs; a variant no install on
    // this machine recorded needs the feed to turn it into a spec.
    let Some(variant) = configured else {
        return RoleResolution::Chosen(ActiveModel { role, spec: pin, from: ActiveFrom::Pin });
    };
    let Some(key) = key_for_role(role).map(str::to_owned) else {
        return RoleResolution::Chosen(ActiveModel { role, spec: pin, from: ActiveFrom::Pin });
    };
    match installed.iter().find(|model| model.variant == variant) {
        Some(record) => RoleResolution::Chosen(ActiveModel {
            role,
            spec: spec_from_record(record),
            from: ActiveFrom::Config { key, variant: variant.to_owned() },
        }),
        None => RoleResolution::NeedsFeed { key, variant: variant.to_owned() },
    }
}

/// The `[dictate]` settings a config dir loads, for the offline bench in
/// `forge-dictate-bench`: the config's own shape stays workspace-private,
/// and this answers only the section those tools resolve roles from.
#[cfg(any(test, feature = "testing"))]
pub fn dictate_settings(config_dir: &Path) -> Result<forge_dictate::host::DictateSettings, String> {
    crate::config::load_from_dir(config_dir)
        .map(|loaded| loaded.dictate)
        .map_err(|error| format!("forge.toml could not be read: {error}"))
}

/// The `[tts]` settings a config dir loads, on the same terms.
#[cfg(any(test, feature = "testing"))]
pub fn tts_settings(config_dir: &Path) -> Result<crate::tts::TtsSettings, String> {
    crate::config::load_from_dir(config_dir)
        .map(|loaded| loaded.tts)
        .map_err(|error| format!("forge.toml could not be read: {error}"))
}

impl Workspace {
    /// Every model downloaded from the feed on this machine, oldest first.
    pub fn installed_models(&self) -> Vec<InstalledModel> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Vec::new() };
        match crate::store::dictate_models::installed(db) {
            Ok(rows) => rows,
            // A store that cannot be read is a list that would silently read
            // as empty, which looks the same as a machine with nothing on it.
            Err(error) => {
                tracing::warn!(
                    event_name = "dictate_installed_read_failed",
                    %error,
                    "the installed models could not be read; the read shows none"
                );
                Vec::new()
            }
        }
    }

    /// The install prelude, without the spawn: the speaking-variant check,
    /// the enabled check, the `Installing` guard, and setting the state to
    /// `Downloading`. The boot path starts here.
    pub(crate) fn begin_install(&self, variant: &str) -> Result<(), DispatchError> {
        let Some(speaking) = crate::tts::SpeakingVariant::named(variant) else {
            return Err(DispatchError::VoiceOff {
                reason: format!("{variant} is not a known speaking variant"),
            });
        };
        if !self.config_arc().tts.enabled {
            return Err(DispatchError::VoiceOff { reason: "[tts] enabled is false".to_owned() });
        }
        let mut state = self.dictate_install.lock();
        if matches!(*state, InstallState::Downloading { .. }) {
            return Err(DispatchError::Installing);
        }
        // Name the speaking variant's file now, so the speaking row reads
        // "downloading" from the first tick rather than "waiting" until the
        // Hub answers.
        *state = InstallState::Downloading { file: speaking.file.to_owned(), got: 0, total: 0 };
        Ok(())
    }

    /// Take the install no further, naming the step that stopped.
    fn fail_install(&self, file: String, reason: String) {
        *self.dictate_install.lock() = InstallState::Failed { file, reason };
    }

    fn note_download(&self, file: &str, got: u64, total: u64) {
        *self.dictate_install.lock() =
            InstallState::Downloading { file: file.to_owned(), got, total };
    }

    /// Name the file while the doc is still being read, so the speaking row
    /// names it from the first tick.
    fn set_install_file(&self, file: &str, total: u64) {
        self.note_download(file, 0, total);
    }

    /// Record a downloaded model, answering whether the store took it.
    ///
    /// `false` is a store that could not write, which is the caller's to act
    /// on: a file nothing recorded is a file the boot cannot resolve and the
    /// bench cannot see, so the install path takes the bytes back rather than
    /// leaving one behind.
    fn record_installed(&self, model: &InstalledModel) -> bool {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else {
            tracing::warn!(
                event_name = "dictate_install_record_failed",
                file = %model.file,
                "no store is open; the download was not recorded"
            );
            return false;
        };
        match crate::store::dictate_models::record_installed(db, model) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    event_name = "dictate_install_record_failed",
                    %error,
                    file = %model.file,
                    "the download was not recorded; the boot cannot resolve it and the bench \
                     cannot see it"
                );
                false
            }
        }
    }

    /// The models read, pushed on a state change it draws.
    pub(crate) fn push_models(&self) {
        let models = self.dictate_models();
        let _ = self.update_sender().send(SessionUpdate::DictateModelsChanged { models });
    }

    /// Fetch, check and record one speaking variant. Every failure lands as
    /// an `InstallState::Failed` whose reason is its own, so the speaking
    /// row says which step stopped rather than that something did.
    pub(crate) async fn run_install(self: Arc<Self>, variant: String) {
        let Some(speaking) = crate::tts::SpeakingVariant::named(&variant) else {
            return self
                .fail_install(String::new(), format!("{variant} is not a known speaking variant"));
        };
        self.run_speaking_install(speaking).await;
    }

    /// Install one speaking variant: read the Hub's current revision, take
    /// the variant's ONNX file and every named voice at that revision, and
    /// record the set only once every digest matched.
    async fn run_speaking_install(self: Arc<Self>, speaking: crate::tts::SpeakingVariant) {
        use crate::hub;
        use crate::tts::{HUB_REPO, SpeakingInstall, VoiceFile};

        let Some(dir) = self.config_arc().tts.models_dir() else {
            return self.fail_install(
                speaking.file.to_owned(),
                "no models directory is configured".to_owned(),
            );
        };
        let hub = match self.hub() {
            Ok(hub) => hub,
            Err(reason) => return self.fail_install(speaking.file.to_owned(), reason),
        };
        let revision = match hub.revision(HUB_REPO).await {
            Ok(revision) => revision,
            Err(reason) => return self.fail_install(speaking.file.to_owned(), reason),
        };
        let blobs = match hub.blobs(HUB_REPO, &revision).await {
            Ok(blobs) => blobs,
            Err(reason) => return self.fail_install(speaking.file.to_owned(), reason),
        };
        let files = match hub::speaking_files(&blobs, speaking.path) {
            Ok(files) => files,
            Err(reason) => return self.fail_install(speaking.file.to_owned(), reason),
        };
        if let Err(reason) = hub::verify_release(&speaking, &files.model) {
            return self.fail_install(speaking.file.to_owned(), reason);
        }
        let Some(model_sha256) = files.model.sha256.clone() else {
            return self.fail_install(
                speaking.file.to_owned(),
                format!("{} publishes no digest", files.model.path),
            );
        };
        let total = files.model.size + files.voices.iter().map(|voice| voice.size).sum::<u64>();
        self.set_install_file(speaking.file, total);
        self.push_models();

        // Every file this run creates, so a failure part way through a
        // multi-hundred-megabyte set leaves nothing behind. A file that was
        // already here belongs to an earlier install and stays.
        let mut written: Vec<(std::path::PathBuf, bool)> = Vec::new();

        let model = dir.join(speaking.file);
        let existed = model.exists();
        if let Err(reason) =
            download_blob(&self, &*hub, &revision, &files.model, &model, speaking.file, 0, total)
                .await
        {
            remove_written(&written);
            return self.fail_install(speaking.file.to_owned(), reason);
        }
        written.push((model, existed));

        let mut done = files.model.size;
        let mut voices = Vec::with_capacity(files.voices.len());
        for blob in &files.voices {
            let Some(name) = hub::voice_id(&blob.path) else {
                continue;
            };
            let Some(sha256) = blob.sha256.clone() else {
                remove_written(&written);
                return self.fail_install(
                    speaking.file.to_owned(),
                    format!("{} publishes no digest", blob.path),
                );
            };
            let dest = dir.join("voices").join(format!("{name}.bin"));
            let existed = dest.exists();
            if let Err(reason) =
                download_blob(&self, &*hub, &revision, blob, &dest, speaking.file, done, total)
                    .await
            {
                remove_written(&written);
                return self.fail_install(speaking.file.to_owned(), reason);
            }
            written.push((dest, existed));
            done += blob.size;
            voices.push(VoiceFile { name: name.to_owned(), size: blob.size, sha256 });
        }

        let install = SpeakingInstall {
            variant: speaking.variant.to_owned(),
            revision,
            model: speaking.file.to_owned(),
            model_size: files.model.size,
            model_sha256,
            voices,
            at: rfc3339_now(),
        };
        if !self.record_speaking_install(&install) {
            remove_written(&written);
            self.fail_install(
                speaking.file.to_owned(),
                "the download could not be recorded".to_owned(),
            );
            return;
        }
        *self.dictate_install.lock() = InstallState::Idle;
    }

    /// Record one speaking install, answering whether the store took it.
    fn record_speaking_install(&self, install: &crate::tts::SpeakingInstall) -> bool {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else {
            tracing::warn!(
                event_name = "speaking_install_record_failed",
                variant = %install.variant,
                "no store is open; the download was not recorded"
            );
            return false;
        };
        match crate::store::speaking_models::record_installed(db, install) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    event_name = "speaking_install_record_failed",
                    %error,
                    variant = %install.variant,
                    "the download was not recorded; the boot and bench cannot resolve the \
                     speaking model"
                );
                false
            }
        }
    }
}

/// Take back the files a failed install created, leaving files that were
/// already on disk alone.
fn remove_written(written: &[(std::path::PathBuf, bool)]) {
    for (path, existed) in written {
        if !existed {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Fetch one file of a speaking install, reporting the whole set's progress.
///
/// `state_file` is the install's own file name, not the destination's: the
/// speaking row matches the state's file against the variant's model, so a
/// voice leg that named its own file would leave the row "waiting" for the
/// rest of the set.
async fn download_blob(
    workspace: &Arc<Workspace>,
    hub: &dyn crate::hub::HubPort,
    revision: &str,
    blob: &crate::hub::HubBlob,
    dest: &std::path::Path,
    state_file: &str,
    base: u64,
    total: u64,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};

    let last = AtomicU64::new(u64::MAX);
    hub.download(crate::tts::HUB_REPO, revision, blob, dest, &mut |written| {
        let got = base + written;
        let percent = got.saturating_mul(100).checked_div(total).unwrap_or(0);
        if last.swap(percent, Ordering::Relaxed) != percent {
            workspace.note_download(state_file, got, total);
            workspace.push_models();
        }
    })
    .await
}

/// The spec one feed entry describes for the quant a row draws: where the
/// file is, the entry's own byte length, the digest where its host publishes
/// one, and the facts both carry.
///
/// The Hub's entries carry the URL and the digest themselves; the speech
/// feed's carry neither, so its documents are read for the link - which is
/// also where that feed's files' only verification (the byte length) comes
/// from.
async fn spec_for_entry(
    source: CatalogueSource,
    entry: &CatalogueEntry,
    download: &Download,
) -> Result<ModelSpec, String> {
    let url = if let Some(url) = download.url.clone() {
        url
    } else {
        let variant = entry.variant.clone();
        let repo = entry.published_repo.clone();
        let links = tokio::task::spawn_blocking(move || {
            forge_dictate::catalogue::download_links(&source, &variant, repo.as_deref())
        })
        .await
        .map_err(|join| join.to_string())?
        .map_err(|error| error.to_string())?;
        match links.into_iter().find(|(file, _)| file == &download.filename) {
            Some((_, url)) => url,
            None => {
                return Err(format!(
                    "the feed's documents carry no download for {}",
                    download.filename
                ));
            }
        }
    };
    Ok(forge_dictate::spec_for_download(
        &download.filename,
        &url,
        download.size_bytes,
        download.sha256.clone(),
        ModelFacts {
            quant: Some(download.quant.clone()),
            params: entry.params,
            license: entry.license.as_ref().map(|license| license.display.clone()),
            // What loads the file: the speech models run on transcribe.cpp
            // and a normalizer is llama.cpp's, which is the entry's own kind
            // saying so rather than a guess about the feed.
            runtime: Some(match entry.kind {
                EntryKind::Asr => "transcribe.cpp".to_owned(),
                EntryKind::Normalizer => "llama.cpp".to_owned(),
            }),
        },
    ))
}

/// The download the row draws: the preferred quant chain, most wanted first.
fn preferred_download(entry: &CatalogueEntry) -> Option<&Download> {
    PREFERRED_DOWNLOADS
        .iter()
        .find_map(|quant| entry.downloads.iter().find(|download| &download.quant == quant))
}

impl Workspace {
    /// The models the roles run, as the preflight resolved them: the
    /// compiled pins until that resolution lands, then whatever the config
    /// key or the compiled pin answered, per role.
    pub fn active_models(&self) -> Vec<(DictateRole, ActiveModel)> {
        self.dictate.state.active.lock().clone()
    }

    /// Resolve every role's model, fresh: the config key when set, else
    /// the compiled pin.
    ///
    /// The key's variant resolves through the installed record first, a
    /// local read; a variant that is not on disk reaches the feed's doc
    /// table, which is the download source and the only network call here.
    /// A key that resolves through neither is an error naming the key,
    /// which the preflight renders as the reason forge stops.
    pub(crate) async fn resolve_active(
        &self,
        settings: &DictateSettings,
    ) -> Result<Vec<(DictateRole, ActiveModel)>, String> {
        let mut resolved = Vec::new();
        for (role, pin) in settings.model_specs() {
            let configured = match role {
                DictateRole::Transcribing => settings.transcribe_model.as_deref(),
                DictateRole::Normalization => settings.cleanup_model.as_deref(),
                // The speaking role resolves off `[tts]`, never this list.
                DictateRole::Speaking => None,
            };
            let installed = self.installed_models();
            match resolve_role(role, pin, configured, &installed) {
                RoleResolution::Chosen(model) => resolved.push((role, model)),
                RoleResolution::NeedsFeed { key, variant } => {
                    let spec = self.resolve_variant(&key, &variant).await?;
                    resolved.push((
                        role,
                        ActiveModel { role, spec, from: ActiveFrom::Config { key, variant } },
                    ));
                }
            }
        }
        Ok(resolved)
    }

    /// The model a config key names: the installed record, else the feed's
    /// doc table, else nothing.
    async fn resolve_variant(&self, key: &str, variant: &str) -> Result<ModelSpec, String> {
        if let Some(installed) =
            self.installed_models().into_iter().find(|model| model.variant == variant)
        {
            return Ok(spec_from_record(&installed));
        }
        let Some(entry) = self.catalogue_entry_for(variant).await else {
            return Err(format!(
                "[dictate] {key} names {variant}, which is neither an installed model nor a \
                 catalogue entry"
            ));
        };
        let Some(download) = preferred_download(&entry).cloned() else {
            return Err(format!(
                "[dictate] {key} names {variant}, which ships no quantisation this machine would \
                 run"
            ));
        };
        spec_for_entry(self.catalogue_source(), &entry, &download)
            .await
            .map_err(|reason| format!("[dictate] {key} names {variant}: {reason}"))
    }

    /// The feed's entry for one variant: the loaded feed, or one catalogue
    /// fetch when the loaded feed does not carry it.
    ///
    /// The fetch is what keeps a config key working on a fresh machine,
    /// whose local store and cache both predate the variant.
    async fn catalogue_entry_for(&self, variant: &str) -> Option<CatalogueEntry> {
        let loaded = {
            let state = self.dictate_catalogue.lock();
            state.catalogue.as_ref().and_then(|catalogue| {
                catalogue.entries.iter().find(|entry| entry.variant == variant).cloned()
            })
        };
        if loaded.is_some() {
            return loaded;
        }
        let fetched = self.fetch_catalogue_once().await.ok()?;
        fetched.entries.into_iter().find(|entry| entry.variant == variant)
    }

    /// Record a config-resolved model the preflight has just fetched, so
    /// the installed records and the next boot's resolution both see it.
    ///
    /// Only the config leg reaches here: the compiled pins are not
    /// recorded, because nothing here names their variant without the feed.
    pub(crate) fn record_resolved_installs(&self, resolved: &[(DictateRole, ActiveModel)]) {
        for (_, model) in resolved {
            let ActiveFrom::Config { variant, .. } = &model.from else { continue };
            if self.installed_models().iter().any(|installed| &installed.variant == variant) {
                continue;
            }
            self.record_installed(&InstalledModel {
                variant: variant.clone(),
                file: model.spec.file.clone(),
                url: model.spec.url.clone(),
                size: model.spec.size,
                facts: model.spec.facts.clone(),
                at: rfc3339_now(),
            });
        }
    }
}

/// A `SystemTime` as RFC 3339, the stamp a result is comparable by.
pub(crate) fn rfc3339_now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests_install {
    use super::*;
    use crate::catalogue::tests_catalogue_view::{entry_under, serve, serve_with, source};
    use crate::{DispatchError, Workspace};
    use forge_dictate::catalogue::Catalogue;

    /// One fetched feed carrying the given entries, as the install path
    /// reads it: the variant lookup goes through this state.
    fn catalogue_of(entries: Vec<forge_dictate::catalogue::CatalogueEntry>) -> Catalogue {
        Catalogue {
            fetched_at: "2026-10-06T00:00:00Z".to_owned(),
            release: None,
            entries,
            skipped: 0,
        }
    }

    /// A doc body shaped like the feed's own: the marked table carrying
    /// one quant row, its link pointing back at the loopback that serves it.
    fn doc_body(base: &str, variant: &str, file: &str) -> Vec<u8> {
        format!(
            "# {variant}\n\n<!-- catalog:downloads -->\n\
             | Quantization | Download | Size |\n\
             | --- | --- | ---: |\n\
             | Q4_K_M | [{file}]({base}/weights/{file}) | 6 B |\n\
             <!-- /catalog -->\n"
        )
        .into_bytes()
    }

    /// Everything a store-backed test holds alive: the stub and the
    /// directories the models and the record land in. A plain stub keeps
    /// `db` at `None`, so recording is silently skipped there and a read-back
    /// test would pass vacuously.
    struct Fixture {
        ws: Arc<Workspace>,
        _models: tempfile::TempDir,
        _store: tempfile::TempDir,
    }

    /// A fixture with the `[dictate]` model keys a resolution test needs.
    fn fixture_with(transcribe_model: Option<&str>, cleanup_model: Option<&str>) -> Fixture {
        fixture_built(|config| {
            config.dictate.transcribe_model = transcribe_model.map(str::to_owned);
            config.dictate.cleanup_model = cleanup_model.map(str::to_owned);
        })
    }

    /// A fixture with anything else a test needs set on the config before
    /// the workspace is built.
    fn fixture_built(configure: impl FnOnce(&mut crate::config::LoadedConfig)) -> Fixture {
        let config_dir = tempfile::tempdir().expect("a config dir");
        let models = tempfile::tempdir().expect("a models dir");
        let store = tempfile::tempdir().expect("a store dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.dictate.enabled = true;
        config.dictate.models_dir = Some(models.path().to_string_lossy().into_owned());
        configure(&mut config);
        let (ws, _updates) =
            Workspace::testing_stub_with_config(config_dir.path().to_path_buf(), config)
                .expect("the stub builds");
        ws.install_db_for_test(
            crate::store::Db::open(&store.path().join("db.redb")).expect("the store opens"),
        );
        Fixture { ws, _models: models, _store: store }
    }

    /// The `[dictate]` settings a resolution test resolves against.
    fn settings_of(ws: &Workspace) -> DictateSettings {
        ws.config_arc().dictate.clone()
    }

    /// Put one variant in the installed set, as an install of it would.
    fn record_installed_model(ws: &Workspace, variant: &str) {
        ws.record_installed(&InstalledModel {
            variant: variant.to_owned(),
            file: format!("{variant}-Q4_K_M.gguf"),
            url: format!("https://weights.invalid/{variant}-Q4_K_M.gguf"),
            size: 6,
            facts: ModelFacts { quant: Some("Q4_K_M".to_owned()), ..ModelFacts::default() },
            at: "2026-10-06T00:00:00Z".to_owned(),
        });
    }

    /// A late failure takes back the files this run created and leaves the
    /// ones an earlier install already had.
    #[test]
    fn a_failed_install_takes_back_only_what_it_created() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let created = dir.path().join("model_quantized.onnx");
        let kept = dir.path().join("af_heart.bin");
        std::fs::write(&created, b"new").expect("written");
        std::fs::write(&kept, b"old").expect("written");

        remove_written(&[(created.clone(), false), (kept.clone(), true)]);

        assert!(!created.exists(), "the model this run wrote goes");
        assert!(kept.exists(), "a voice an earlier install wrote stays");
    }

    /// A configured speaking model is the config leg; absent, the compiled
    /// pin answers.
    #[test]
    fn a_configured_speaking_model_answers_the_config_else_the_pin() {
        let Fixture { ws, .. } = fixture_built(|config| config.tts.enabled = true);
        assert_eq!(ws.speaking_variant().0.variant, crate::tts::PINNED_VARIANT);
        assert!(matches!(ws.speaking_variant().1, crate::tts::SpeakingFrom::Pin));

        let Fixture { ws, .. } = fixture_built(|config| {
            config.tts.enabled = true;
            config.tts.speaking_model = Some("kokoro-82m-fp16".to_owned());
        });
        assert_eq!(ws.speaking_variant().0.variant, "kokoro-82m-fp16");
        assert!(matches!(ws.speaking_variant().1, crate::tts::SpeakingFrom::Config));
    }

    /// An installed speaking variant resolves to the model and every voice,
    /// each with the digest its install recorded, so a load checks the whole
    /// set rather than the model alone.
    #[test]
    fn an_installed_speaking_variant_resolves_to_its_files_with_every_digest() {
        let Fixture { ws, .. } = fixture_built(|config| config.tts.enabled = true);
        let install = crate::tts::SpeakingInstall {
            variant: crate::tts::PINNED_VARIANT.to_owned(),
            revision: "rev".to_owned(),
            model: "model_quantized.onnx".to_owned(),
            model_size: 7,
            model_sha256: "aa".repeat(32),
            voices: vec![
                crate::tts::VoiceFile {
                    name: "af_heart".to_owned(),
                    size: 5,
                    sha256: "bb".repeat(32),
                },
                crate::tts::VoiceFile {
                    name: "bf_emma".to_owned(),
                    size: 5,
                    sha256: "cc".repeat(32),
                },
            ],
            at: "2026-11-02T00:00:00Z".to_owned(),
        };
        assert!(ws.record_speaking_install(&install), "the fixture's store records");

        let files = ws.speaking_files().expect("the installed variant resolves");
        assert_eq!(files.digests.len(), 3, "the model and both voices carry a digest");
        assert!(
            files.digests.iter().any(|(path, digest)| path.ends_with("voices/af_heart.bin")
                && digest == &"bb".repeat(32)),
            "a voice's own digest rides with its file",
        );
    }

    /// One role's resolved model.
    fn role_model(resolved: &[(DictateRole, ActiveModel)], role: DictateRole) -> &ActiveModel {
        &resolved.iter().find(|(resolved, _)| *resolved == role).expect("the role resolves").1
    }

    /// A config key resolves through the installed record when one carries
    /// its variant, and the cleanup role keeps its compiled pin.
    #[tokio::test]
    async fn a_config_key_resolves_through_the_installed_record() {
        let fixture = fixture_with(Some("keyed"), None);
        record_installed_model(&fixture.ws, "keyed");
        let settings = settings_of(&fixture.ws);

        let resolved = fixture.ws.resolve_active(&settings).await.expect("the key resolves");

        let transcribing = role_model(&resolved, DictateRole::Transcribing);
        assert_eq!(transcribing.spec.file, "keyed-Q4_K_M.gguf", "the key's variant");
        assert_eq!(
            transcribing.from,
            ActiveFrom::Config { key: "transcribe_model".to_owned(), variant: "keyed".to_owned() },
            "and the resolution names the key that holds the role"
        );
        // A transcribe_model key must not leak into the cleanup role.
        let normalizer = role_model(&resolved, DictateRole::Normalization);
        assert_eq!(
            normalizer.spec.file,
            forge_dictate::ModelSpec::s1_mini_f16().file,
            "the cleanup role still runs the compiled pin",
        );
        assert_eq!(normalizer.from, ActiveFrom::Pin);
    }

    /// A config key with no installed record resolves through the feed's
    /// entry: the key works on a fresh machine whose store predates it.
    #[tokio::test]
    async fn a_config_key_with_no_installed_record_resolves_through_the_feed() {
        let fixture = fixture_with(Some("keyed"), None);
        let file = "keyed-Q4_K_M.gguf";
        let base = serve_with(|base| {
            vec![("/docs/keyed.md".to_owned(), 200, doc_body(base, "keyed", file))]
        });
        *fixture.ws.test_catalogue_source.lock() = Some(source(&base));
        fixture.ws.dictate_catalogue.lock().catalogue = Some(catalogue_of(vec![entry_under(
            "keyed",
            r#"["en"]"#,
            300.0,
            4.0,
            6,
            "mit",
            "MIT",
        )]));
        let settings = settings_of(&fixture.ws);

        let resolved =
            fixture.ws.resolve_active(&settings).await.expect("the feed answers the key");

        let transcribing = role_model(&resolved, DictateRole::Transcribing);
        assert_eq!(transcribing.spec.file, file, "the feed entry's file");
        assert_eq!(transcribing.spec.size, 6, "the feed entry's byte length");
        assert_eq!(
            transcribing.from,
            ActiveFrom::Config { key: "transcribe_model".to_owned(), variant: "keyed".to_owned() },
        );
    }

    /// With no config key, the compiled pin stands, for both roles.
    #[tokio::test]
    async fn without_a_key_the_pin_stands() {
        let fixture = fixture_with(None, None);
        let settings = settings_of(&fixture.ws);

        let resolved = fixture.ws.resolve_active(&settings).await.expect("the pins resolve");

        let transcribing = role_model(&resolved, DictateRole::Transcribing);
        assert_eq!(transcribing.spec.file, "cohere-transcribe-03-2026-Q4_K_M.gguf");
        assert_eq!(transcribing.from, ActiveFrom::Pin);
        assert_eq!(role_model(&resolved, DictateRole::Normalization).spec.file, "s1-mini-f16.gguf");
    }

    /// A key naming a variant the installed set and the feed both lack is
    /// the one resolution failure: the error names the key and the
    /// variant, and the preflight renders it as the reason forge stops.
    #[tokio::test]
    async fn a_key_naming_a_variant_that_resolves_to_nothing_fails_boot_by_name() {
        let fixture = fixture_with(Some("ghost"), None);
        let base = serve(vec![("/catalog", 200, b"[]".to_vec())]);
        *fixture.ws.test_catalogue_source.lock() = Some(source(&base));
        let settings = settings_of(&fixture.ws);

        let err =
            fixture.ws.resolve_active(&settings).await.expect_err("nothing names the variant");

        assert!(
            err.contains("[dictate] transcribe_model"),
            "the error names the key that cannot be answered, got: {err}"
        );
        assert!(err.contains("ghost"), "and the variant it names, got: {err}");
    }

    /// A config-resolved variant the preflight has fetched is recorded as
    /// installed - the record the next boot's resolution reads - and
    /// recording it again changes nothing.
    #[tokio::test]
    async fn a_key_resolved_variant_is_recorded_as_installed_once() {
        let fixture = fixture_with(None, None);
        let resolved = vec![(
            DictateRole::Transcribing,
            ActiveModel {
                role: DictateRole::Transcribing,
                spec: forge_dictate::spec_for_download(
                    "granite-Q4_K_M.gguf",
                    "https://weights.invalid/granite-Q4_K_M.gguf",
                    6,
                    None,
                    ModelFacts { quant: Some("Q4_K_M".to_owned()), ..ModelFacts::default() },
                ),
                from: ActiveFrom::Config {
                    key: "transcribe_model".to_owned(),
                    variant: "granite".to_owned(),
                },
            },
        )];

        fixture.ws.record_resolved_installs(&resolved);
        fixture.ws.record_resolved_installs(&resolved);

        let installed = fixture.ws.installed_models();
        assert_eq!(installed.len(), 1, "one record per variant, however many boots fetch it");
        assert_eq!(installed[0].variant, "granite");
        assert_eq!(installed[0].file, "granite-Q4_K_M.gguf");
        assert_eq!(installed[0].url, "https://weights.invalid/granite-Q4_K_M.gguf");
        assert_eq!(installed[0].facts.quant.as_deref(), Some("Q4_K_M"));
    }

    /// A pinned role is not recorded: its record is not what a pin
    /// resolves through, so recording it would invent a download.
    #[tokio::test]
    async fn a_pinned_role_is_not_recorded_as_installed() {
        let fixture = fixture_with(None, None);
        let resolved = vec![(
            DictateRole::Transcribing,
            ActiveModel {
                role: DictateRole::Transcribing,
                spec: forge_dictate::ModelSpec::cohere_transcribe_q4_k_m(),
                from: ActiveFrom::Pin,
            },
        )];

        fixture.ws.record_resolved_installs(&resolved);

        assert!(fixture.ws.installed_models().is_empty(), "a pin records nothing");
    }

    /// **The variant whose only document is the README.** Moonshine's
    /// language fine-tunes - and breeze - have no page in the docs tree at
    /// all, so the download link can only come from the published repo's
    /// README: a 404 on the doc must fall through to it, not end the
    /// resolution. (Measured against the real feed: 60 of 74 variants have a
    /// per-variant doc, 14 have only the README, and every one is reachable
    /// from one of the two.)
    #[tokio::test]
    async fn a_key_with_no_installed_record_reads_the_link_from_the_readme_when_the_doc_is_missing()
    {
        let fixture = fixture_with(Some("moonshine-base-ar"), None);
        fixture.ws.dictate_catalogue.lock().catalogue = Some(catalogue_of(vec![
            forge_dictate::catalogue::parse_entry(
                r#"{"schema":"transcribe-catalog-v1","variant":"moonshine-base-ar",
                    "published_repo":"handy-computer/moonshine-base-ar-gguf",
                    "downloads":[{"quant":"Q8_0","filename":"moonshine-base-ar-Q8_0.gguf","size_bytes":6}]}"#,
            )
            .expect("the synthetic entry parses"),
        ]));
        let file = "moonshine-base-ar-Q8_0.gguf";
        let base = serve_with(|base| {
            vec![
                // Nothing under /docs for this variant: unrouted paths 404,
                // which is exactly what the real tree answers for it.
                (
                    String::from("/repos/handy-computer/moonshine-base-ar-gguf/raw/main/README.md"),
                    200,
                    format!(
                        "# moonshine-base-ar\n\n| Quant | Download |\n| --- | --- |\n\
                         | Q8_0 | [{file}]({base}/weights/{file}) |\n"
                    )
                    .into_bytes(),
                ),
            ]
        });
        *fixture.ws.test_catalogue_source.lock() = Some(source(&base));
        let settings = settings_of(&fixture.ws);

        let resolved =
            fixture.ws.resolve_active(&settings).await.expect("the README answers the key");

        let transcribing = role_model(&resolved, DictateRole::Transcribing);
        assert_eq!(transcribing.spec.file, file, "the README's link names the file");
        assert_eq!(
            transcribing.spec.url,
            format!("{base}/weights/{file}"),
            "the URL that link points at"
        );
        assert_eq!(transcribing.spec.size, 6, "the entry's own byte length");
        assert_eq!(
            transcribing.from,
            ActiveFrom::Config {
                key: "transcribe_model".to_owned(),
                variant: "moonshine-base-ar".to_owned(),
            },
        );
    }

    /// **A Hub entry resolves by its own url and keeps its own digest.**
    /// The speech feed's entries carry neither, so the resolution reads their
    /// doc table; this one is the Hub's - the url the entry carries is what
    /// the spec names, and the digest rides the spec for the fetch to verify.
    #[tokio::test]
    async fn a_hub_entry_resolves_by_its_url_and_keeps_its_digest() {
        let good = "0c6bee82a304781cb9fefa1dda4bfa5f5b8be07d9f6f77918f2d96854ce5165e";
        let entry = forge_dictate::catalogue::parse_entry(&format!(
            r#"{{"schema":"transcribe-catalog-v1","variant":"owner/norm-a",
                "kind":"normalizer",
                "downloads":[{{"quant":"Q4_K_M","filename":"norm-a-Q4_K_M.gguf",
                    "size_bytes":8,"sha256":"{good}",
                    "url":"https://weights.invalid/norm-a-Q4_K_M.gguf"}}]}}"#
        ))
        .expect("the synthetic entry parses");
        assert_eq!(
            entry.downloads[0].url.as_deref(),
            Some("https://weights.invalid/norm-a-Q4_K_M.gguf"),
            "the entry's own url rides its download"
        );
        let fixture = fixture_with(None, Some("owner/norm-a"));
        fixture.ws.dictate_catalogue.lock().catalogue = Some(catalogue_of(vec![entry]));
        let settings = settings_of(&fixture.ws);

        let resolved = fixture.ws.resolve_active(&settings).await.expect("the Hub entry answers");

        let normalizer = role_model(&resolved, DictateRole::Normalization);
        assert_eq!(normalizer.spec.file, "norm-a-Q4_K_M.gguf");
        assert_eq!(
            normalizer.spec.url, "https://weights.invalid/norm-a-Q4_K_M.gguf",
            "the entry's own url is what the spec names"
        );
        assert_eq!(normalizer.spec.size, 8);
        assert_eq!(
            normalizer.spec.sha256.as_deref(),
            Some(good),
            "the digest rides the spec for the fetch to verify"
        );
        assert_eq!(
            normalizer.from,
            ActiveFrom::Config {
                key: "cleanup_model".to_owned(),
                variant: "owner/norm-a".to_owned(),
            },
        );
    }

    /// With `[tts]` off there is no speaking engine to run an install for,
    /// so the prelude refuses by name.
    #[test]
    fn a_speaking_install_refuses_by_name_with_speech_off() {
        let (ws, _updates) = Workspace::testing_stub();
        let variant = crate::tts::SpeakingVariant::pinned();

        let err = ws.begin_install(variant.variant).expect_err("no speech, no install");

        assert!(matches!(err, DispatchError::VoiceOff { .. }), "got: {err:?}");
    }

    /// A second install while one is downloading is refused, and the one in
    /// flight is untouched.
    #[test]
    fn an_install_while_one_is_downloading_is_refused() {
        let fixture = fixture_built(|config| config.tts.enabled = true);
        let in_flight =
            InstallState::Downloading { file: "half.onnx".to_owned(), got: 1, total: 6 };
        *fixture.ws.dictate_install.lock() = in_flight.clone();
        let variant = crate::tts::SpeakingVariant::pinned();

        let err = fixture
            .ws
            .begin_install(variant.variant)
            .expect_err("a second install must be refused");

        assert!(matches!(err, DispatchError::Installing), "got: {err:?}");
        assert_eq!(
            *fixture.ws.dictate_install.lock(),
            in_flight,
            "the refusal leaves the install in flight"
        );
    }
}
