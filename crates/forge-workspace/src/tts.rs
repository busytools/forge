//! The `[tts]` section: what the speaking role runs, the Hugging Face
//! install that supplies it, and the read the models page draws.

use std::path::PathBuf;

use forge_dictate::{ModelFacts, ModelSpec};
use serde::Deserialize;

use crate::dictate::{DictateFailure, DictateModel, DictateModelState, DictateRole};
use crate::install::InstallState;

/// The speaking model's own name. `[tts] speaking_model` accepts this, or one
/// of [`VARIANTS`]' names to pin a quantisation.
pub const SPEAKING_MODEL: &str = "hexgrad/Kokoro-82M";

/// The Hub repository publishing the ONNX export and the style files the
/// engine loads.
pub const HUB_REPO: &str = "onnx-community/Kokoro-82M-v1.0-ONNX";

/// The variant the role runs when nothing chooses another: the int8 export.
pub const PINNED_VARIANT: &str = "kokoro-82m-int8";

/// One ONNX variant of the model the Hub publishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeakingVariant {
    /// The name `[tts] speaking_model` accepts.
    pub variant: &'static str,
    /// The file's path in the repository.
    pub path: &'static str,
    /// The file's own name under the models directory.
    pub file: &'static str,
    pub quant: &'static str,
    /// The release's byte length, for the row drawn before an install.
    pub size: u64,
    /// The release's LFS digest, for the row drawn before an install.
    pub sha256: &'static str,
}

/// The variants the speaking role can run, the int8 model the benchmark
/// measured among them.
pub const VARIANTS: &[SpeakingVariant] = &[
    SpeakingVariant {
        variant: "kokoro-82m-fp32",
        path: "onnx/model.onnx",
        file: "model.onnx",
        quant: "fp32",
        size: 325_532_232,
        sha256: "8fbea51ea711f2af382e88c833d9e288c6dc82ce5e98421ea61c058ce21a34cb",
    },
    SpeakingVariant {
        variant: "kokoro-82m-fp16",
        path: "onnx/model_fp16.onnx",
        file: "model_fp16.onnx",
        quant: "fp16",
        size: 163_234_740,
        sha256: "ba4527a874b42b21e35f468c10d326fdff3c7fc8cac1f85e9eb6c0dfc35c334a",
    },
    SpeakingVariant {
        variant: "kokoro-82m-int8",
        path: "onnx/model_quantized.onnx",
        file: "model_quantized.onnx",
        quant: "int8",
        size: 92_361_116,
        sha256: "fbae9257e1e05ffc727e951ef9b9c98418e6d79f1c9b6b13bd59f5c9028a1478",
    },
];

impl SpeakingVariant {
    /// The variant a name selects: the model's own name picks the pin, and a
    /// variant name picks itself.
    pub fn named(name: &str) -> Option<Self> {
        if name == SPEAKING_MODEL {
            return Some(Self::pinned());
        }
        VARIANTS.iter().copied().find(|variant| variant.variant == name)
    }

    /// The compiled default.
    pub fn pinned() -> Self {
        VARIANTS
            .iter()
            .copied()
            .find(|variant| variant.variant == PINNED_VARIANT)
            .unwrap_or(VARIANTS[0])
    }

    /// The row a spec-driven read draws before an install lands.
    pub fn spec(&self) -> ModelSpec {
        ModelSpec {
            file: self.file.to_owned(),
            url: format!("https://huggingface.co/{HUB_REPO}/resolve/main/{}", self.path),
            size: self.size,
            sha256: Some(self.sha256.to_owned()),
            facts: ModelFacts {
                quant: Some(self.quant.to_owned()),
                params: Some(82_000_000),
                license: Some("Apache-2.0".to_owned()),
                runtime: Some("onnx".to_owned()),
            },
        }
    }
}

/// One style file the install fetched.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VoiceFile {
    /// The voice id: the file's stem.
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// What one installed variant is made of, as the install recorded it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpeakingInstall {
    pub variant: String,
    /// The Hub revision every file was fetched at, so the set is pinned.
    pub revision: String,
    /// The model's file name under the models directory.
    pub model: String,
    pub model_size: u64,
    pub model_sha256: String,
    /// The style files, by voice id.
    pub voices: Vec<VoiceFile>,
    /// RFC 3339.
    pub at: String,
}

impl SpeakingInstall {
    /// The voice ids this install carried.
    pub fn voice_names(&self) -> Vec<String> {
        self.voices.iter().map(|voice| voice.name.clone()).collect()
    }
}

/// Deliberately narrower than a model spec, for the same reason
/// [`crate::dictate::DictateSettings`] is: a hand-edited URL, byte length or
/// digest is how a file arrives that nothing can verify.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TtsSettings {
    /// Off unless asked for. Turning it on makes the speaking role available;
    /// the active model installs at boot when it is missing.
    #[serde(default)]
    pub enabled: bool,
    /// Where the model files live. Absent uses the platform cache directory.
    #[serde(default)]
    pub models_dir: Option<String>,
    /// The model the role runs. Absent uses the compiled pin; an unknown
    /// name is refused by name.
    #[serde(default)]
    pub speaking_model: Option<String>,
    /// The voice every utterance renders in. Absent uses the engine's own
    /// default; an id that is not installed is refused by name.
    #[serde(default)]
    pub voice: Option<String>,
    /// Upper bound on one utterance's text, as a character estimate at a
    /// rough speaking pace, not one sentence.
    #[serde(default = "default_max_utterance_seconds")]
    pub max_utterance_seconds: u64,
}

fn default_max_utterance_seconds() -> u64 {
    120
}

impl Default for TtsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            models_dir: None,
            speaking_model: None,
            voice: None,
            max_utterance_seconds: default_max_utterance_seconds(),
        }
    }
}

impl TtsSettings {
    /// The variant a configured name selects, refusing an unknown name the
    /// way `[dictate] transcribe_model` does.
    pub fn configured_variant(&self) -> Result<Option<SpeakingVariant>, String> {
        let Some(name) = self.speaking_model.as_deref() else {
            return Ok(None);
        };
        SpeakingVariant::named(name)
            .map(Some)
            .ok_or_else(|| format!("[tts] speaking_model names {name}, which is not a known model"))
    }

    /// Where the model files land.
    pub fn models_dir(&self) -> Option<PathBuf> {
        match self.models_dir.as_deref() {
            Some(dir) => Some(crate::config::expand_home(dir)),
            None => dirs::cache_dir().map(|dir| dir.join("forge-tts")),
        }
    }
}

/// The speaking role's model rows.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TtsSnapshot {
    pub models: Vec<DictateModel>,
}

/// One variant the page draws: whether it is installed, and whether it runs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpeakingVariantView {
    pub variant: String,
    pub file: String,
    pub quant: String,
    pub size: u64,
    pub installed: bool,
    pub active: bool,
}

/// Where the active speaking model came from. A bare name on the wire: the
/// speaking read has one `from`, and a tag object would nest it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakingFrom {
    /// `[tts] speaking_model` names it.
    Config,
    /// The compiled default.
    Pin,
}

/// The speaking half of the models read: whether `[tts]` is on, where the
/// files land, the installed voice ids and the reply voice.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpeakingStatus {
    pub enabled: bool,
    pub models_dir: Option<PathBuf>,
    /// The installed voice ids, sorted.
    pub voices: Vec<String>,
    /// The reply voice: the configured `[tts] voice`, else the engine's
    /// default.
    pub voice: String,
}

/// The voice read: whether `[tts]` is on, where the files land, the speaking
/// model's state, and the voices that model installed.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TtsView {
    pub enabled: bool,
    pub snapshot: TtsSnapshot,
    pub models_dir: Option<PathBuf>,
    /// The model's own name, which `[tts] speaking_model` accepts.
    pub speaking_model: String,
    /// The variant the role runs.
    pub active: SpeakingVariantView,
    /// Where the active variant's choice came from.
    pub from: SpeakingFrom,
    /// Every variant the role can run.
    pub variants: Vec<SpeakingVariantView>,
    /// The installed voice ids, sorted.
    pub voices: Vec<String>,
    /// The configured voice; absent means the engine's default.
    pub voice: Option<String>,
}

impl crate::Workspace {
    /// Every speaking install this machine has recorded.
    pub fn speaking_installs(&self) -> Vec<SpeakingInstall> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Vec::new() };
        match crate::store::speaking_models::installed(db) {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(
                    event_name = "speaking_installed_read_failed",
                    %error,
                    "the speaking installs could not be read; the page shows none"
                );
                Vec::new()
            }
        }
    }

    /// One installed variant, when this machine has it.
    pub fn speaking_install(&self, variant: &str) -> Option<SpeakingInstall> {
        self.speaking_installs().into_iter().find(|install| install.variant == variant)
    }

    /// The variant the role runs: the configured name, else the compiled
    /// pin.
    pub fn speaking_variant(&self) -> (SpeakingVariant, SpeakingFrom) {
        if let Ok(Some(variant)) = self.config_arc().tts.configured_variant() {
            return (variant, SpeakingFrom::Config);
        }
        (SpeakingVariant::pinned(), SpeakingFrom::Pin)
    }

    /// The files the active variant loads, when this machine has them.
    pub fn speaking_files(&self) -> Option<forge_tts::ModelFiles> {
        let (variant, _) = self.speaking_variant();
        let install = self.speaking_install(variant.variant)?;
        self.files_for_install(&install)
    }

    /// The files one installed variant is made of.
    pub fn files_for_install(&self, install: &SpeakingInstall) -> Option<forge_tts::ModelFiles> {
        let dir = self.config_arc().tts.models_dir()?;
        let model = dir.join(&install.model);
        let voices = dir.join("voices");
        let digests =
            std::iter::once((model.clone(), install.model_sha256.clone()))
                .chain(install.voices.iter().map(|voice| {
                    (voices.join(format!("{}.bin", voice.name)), voice.sha256.clone())
                }))
                .collect();
        Some(forge_tts::ModelFiles::new(model, voices).with_digests(digests))
    }

    /// The models page's read.
    pub fn voices(&self) -> TtsView {
        let config = self.config_arc();
        let settings = &config.tts;
        let (active, from) = self.speaking_variant();
        let installs = self.speaking_installs();
        // A variant is installed only when its record is present and the
        // files the engine loads are on disk: an evicted model or voice
        // directory reads as missing, exactly as the boot trigger reads it.
        // The record alone is the install's memory, not the engine's input.
        let installed = |variant: &str| {
            self.speaking_install(variant)
                .and_then(|install| self.files_for_install(&install))
                .is_some_and(|files| files.present())
        };
        let row = |variant: &SpeakingVariant| SpeakingVariantView {
            variant: variant.variant.to_owned(),
            file: variant.file.to_owned(),
            quant: variant.quant.to_owned(),
            size: variant.size,
            installed: installed(variant.variant),
            active: variant.variant == active.variant,
        };
        let active_installed = installed(active.variant);
        let active_voices = installs
            .iter()
            .find(|row| row.variant == active.variant)
            .map(SpeakingInstall::voice_names)
            .unwrap_or_default();
        // While the speaking install runs, the row says what it is doing -
        // fetching or failed - rather than "waiting". The boot's preflight
        // writes this state, so one mapping covers the install.
        let state = if active_installed {
            DictateModelState::Ready
        } else {
            match &*self.dictate_install.lock() {
                InstallState::Downloading { file, got, total } if file.as_str() == active.file => {
                    DictateModelState::Downloading {
                        downloaded: *got,
                        total: *total,
                        resumed_from: None,
                    }
                }
                InstallState::Failed { file, reason } if file.as_str() == active.file => {
                    DictateModelState::Failed(DictateFailure::Other { message: reason.clone() })
                }
                _ => DictateModelState::Pending,
            }
        };
        // The running system's flag, not a saved value the restart has not
        // taken: the tool gate and the registered set read the same one.
        let enabled = self.voice_enabled();
        TtsView {
            enabled,
            snapshot: TtsSnapshot {
                models: if enabled {
                    vec![DictateModel {
                        role: DictateRole::Speaking,
                        file: active.file.to_owned(),
                        state,
                    }]
                } else {
                    Vec::new()
                },
            },
            models_dir: settings.models_dir(),
            speaking_model: SPEAKING_MODEL.to_owned(),
            active: row(&active),
            from,
            variants: VARIANTS.iter().map(row).collect(),
            voices: active_voices,
            voice: settings.voice.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PINNED_VARIANT, SPEAKING_MODEL, SpeakingVariant, TtsSettings};

    #[test]
    fn an_absent_tts_section_is_off() {
        let settings: TtsSettings = toml::from_str("").expect("parses");
        assert!(!settings.enabled);
        assert_eq!(settings.max_utterance_seconds, 120);
        assert!(settings.voice.is_none());
    }

    #[test]
    fn an_unknown_tts_key_fails_the_load() {
        let error = toml::from_str::<TtsSettings>("speek = \"x\"").expect_err("refused");
        assert!(error.to_string().contains("speek"));
    }

    #[test]
    fn the_models_own_name_selects_the_pinned_variant() {
        let variant = SpeakingVariant::named(SPEAKING_MODEL).expect("the name is known");
        assert_eq!(variant.variant, PINNED_VARIANT);
    }

    #[test]
    fn a_variant_name_selects_itself() {
        let variant = SpeakingVariant::named("kokoro-82m-fp16").expect("the name is known");
        assert_eq!(variant.file, "model_fp16.onnx");
    }

    /// The speaking read's `from` is a bare name: the client compares it
    /// against a list of strings, and a tag object would read as unknown.
    #[test]
    fn the_speaking_source_crosses_as_a_bare_name() {
        let value = serde_json::to_value(super::SpeakingFrom::Config).expect("it serializes");
        assert_eq!(value, serde_json::json!("config"));
        let value = serde_json::to_value(super::SpeakingFrom::Pin).expect("it serializes");
        assert_eq!(value, serde_json::json!("pin"));
    }

    #[test]
    fn a_configured_name_that_is_not_a_model_is_refused_by_name() {
        let settings: TtsSettings =
            toml::from_str("speaking_model = \"hexgrad/Kokoro-90M\"").expect("parses");
        let error = settings.configured_variant().expect_err("refused");
        assert!(error.contains("hexgrad/Kokoro-90M"), "got: {error}");
        assert!(error.contains("speaking_model"), "got: {error}");
    }

    /// A save marked restart cannot move the read away from the running
    /// service: the home read and the registered set answer the same flag
    /// until the restart takes it.
    #[tokio::test]
    async fn a_saved_tts_off_does_not_move_the_read_before_the_restart() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(dir.path().join("models").to_string_lossy().into_owned());
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        assert!(workspace.voice_enabled(), "the fixture starts on");
        let _service = workspace.voice_service();

        // The save lands, and the key is marked restart.
        let mut saved = crate::config::LoadedConfig::empty_for_test();
        // The clone carries the running config's tts settings (including the
        // fixture models dir) into the replacement config.
        saved.tts = workspace.config_arc().tts.clone();
        saved.tts.enabled = false;
        *workspace.config.write() = std::sync::Arc::new(saved);

        assert!(workspace.voice_enabled(), "the running service still answers on");
        assert!(workspace.voices().enabled, "the home read follows the service");
        assert_eq!(
            workspace.voices().models_dir,
            Some(dir.path().join("models")),
            "the saved config kept {} rather than falling back to the platform cache",
            dir.path().join("models").display()
        );
    }

    /// The speaking row follows the install in flight: a boot's download is
    /// drawn as `Downloading`, not `Pending`, so the models page's IN USE row
    /// reads "fetching" while the model lands. Deleting the mapping leaves
    /// the row `Pending` and this test red.
    #[tokio::test]
    async fn the_speaking_row_carries_the_downloading_state_while_the_install_runs() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let variant = SpeakingVariant::pinned();
        *workspace.dictate_install.lock() = crate::install::InstallState::Downloading {
            file: variant.file.to_owned(),
            got: 12,
            total: 100,
        };
        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert_eq!(
            row.state,
            crate::dictate::DictateModelState::Downloading {
                downloaded: 12,
                total: 100,
                resumed_from: None,
            }
        );
    }

    /// The speaking row carries the failed state too: an offline boot's
    /// install lands on `InstallState::Failed`, and the row must read
    /// "failed" rather than "waiting". Making the `Failed` arm unreachable
    /// leaves this red.
    #[tokio::test]
    async fn the_speaking_row_carries_the_failed_state_when_the_install_fails() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let variant = SpeakingVariant::pinned();
        *workspace.dictate_install.lock() = crate::install::InstallState::Failed {
            file: variant.file.to_owned(),
            reason: "the Hub is down".to_owned(),
        };
        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert!(
            matches!(row.state, crate::dictate::DictateModelState::Failed(_)),
            "the row drew the failed install as {:?}",
            row.state
        );
        let in_use = workspace.dictate_models().in_use;
        assert!(
            in_use.iter().any(|model| {
                model.role == crate::dictate::DictateRole::Speaking
                    && matches!(model.state, crate::dictate::DictateModelState::Failed(_))
            }),
            "the in-use copy carried the failed install"
        );
    }

    /// A download for another variant is not drawn on the active row: the
    /// file-match guard keeps the fp16 install's progress off the fp32 row.
    #[tokio::test]
    async fn the_speaking_row_ignores_another_variants_download() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let active = SpeakingVariant::pinned();
        let other = SpeakingVariant::named("kokoro-82m-fp16").expect("the fp16 variant is known");
        assert_ne!(other.file, active.file, "the test needs two different files");
        *workspace.dictate_install.lock() = crate::install::InstallState::Downloading {
            file: other.file.to_owned(),
            got: 12,
            total: 100,
        };
        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert_eq!(
            row.state,
            crate::dictate::DictateModelState::Pending,
            "another variant's download was drawn on the active row"
        );
    }

    /// A failure for another variant is not drawn on the active row: the
    /// file-match guard keeps the fp16 failure off the fp32 row. Dropping the
    /// guard leaves this red.
    #[tokio::test]
    async fn the_speaking_row_ignores_another_variants_failure() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let active = SpeakingVariant::pinned();
        let other = SpeakingVariant::named("kokoro-82m-fp16").expect("the fp16 variant is known");
        assert_ne!(other.file, active.file, "the test needs two different files");
        *workspace.dictate_install.lock() = crate::install::InstallState::Failed {
            file: other.file.to_owned(),
            reason: "the Hub is down".to_owned(),
        };
        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert_eq!(
            row.state,
            crate::dictate::DictateModelState::Pending,
            "another variant's failure was drawn on the active row"
        );
    }

    /// The row and the variant list read the files, not the record: an
    /// evicted model draws `Pending`, and the files coming back draw
    /// `Ready`. Reverting `active_installed` to the record alone leaves this
    /// red.
    #[tokio::test]
    async fn the_speaking_row_reads_pending_until_the_files_are_back() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(dir.path().join("models").to_string_lossy().into_owned());
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let variant = SpeakingVariant::pinned();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store opens");
        crate::store::speaking_models::record_installed(
            &db,
            &crate::tts::SpeakingInstall {
                variant: variant.variant.to_owned(),
                revision: "test-revision".to_owned(),
                model: variant.file.to_owned(),
                model_size: variant.size,
                model_sha256: variant.sha256.to_owned(),
                voices: Vec::new(),
                at: "2026-11-11T00:00:00Z".to_owned(),
            },
        )
        .expect("the record lands");
        workspace.install_db_for_test(db);

        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert_eq!(
            row.state,
            crate::dictate::DictateModelState::Pending,
            "a record with no files drew installed"
        );
        assert!(!view.active.installed, "the record alone claimed the variant was installed");

        // The model alone is still not the set: the voice styles are what
        // the engine renders with, so the row stays Pending until they are
        // back. A model-file-only check reads Ready here.
        let model = dir.path().join("models").join(variant.file);
        std::fs::create_dir_all(model.parent().expect("the model dir"))
            .expect("the model dir builds");
        std::fs::write(&model, b"stub").expect("the model file lands");

        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert_eq!(
            row.state,
            crate::dictate::DictateModelState::Pending,
            "a model with no voice styles drew installed"
        );
        assert!(!view.active.installed, "the model alone claimed the variant was installed");

        std::fs::create_dir_all(dir.path().join("models").join("voices"))
            .expect("the voice dir builds");

        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert_eq!(row.state, crate::dictate::DictateModelState::Ready);
        assert!(view.active.installed, "the present files did not read installed");
    }

    /// `begin_install` names the speaking file from the first tick: the row
    /// reads "downloading" before the Hub answers, rather than "waiting".
    /// Reverting the name to an empty string leaves this red.
    #[tokio::test]
    async fn begin_install_names_the_speaking_file() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let variant = SpeakingVariant::pinned();
        workspace.begin_install(variant.variant).expect("the prelude accepts the install");
        assert_eq!(
            *workspace.dictate_install.lock(),
            crate::install::InstallState::Downloading {
                file: variant.file.to_owned(),
                got: 0,
                total: 0,
            }
        );
    }

    /// The trimmed models read carries the speaking status inline: with
    /// `[tts]` on, the effective reply voice (the configured id, not an
    /// optional), the installed voice ids and the configured variant's
    /// source; with `[tts]` off there is no speaking row at all.
    #[tokio::test]
    async fn the_models_read_carries_the_speaking_status_with_speech_on() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let models_dir = dir.path().join("models");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(models_dir.to_string_lossy().into_owned());
        config.tts.speaking_model = Some("kokoro-82m-fp16".to_owned());
        config.tts.voice = Some("bf_emma".to_owned());
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let variant = SpeakingVariant::named("kokoro-82m-fp16").expect("the fp16 variant is known");
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store opens");
        crate::store::speaking_models::record_installed(
            &db,
            &crate::tts::SpeakingInstall {
                variant: variant.variant.to_owned(),
                revision: "test-revision".to_owned(),
                model: variant.file.to_owned(),
                model_size: variant.size,
                model_sha256: variant.sha256.to_owned(),
                voices: vec![
                    crate::tts::VoiceFile {
                        name: "af_heart".to_owned(),
                        size: 4,
                        sha256: "stub-af-heart".to_owned(),
                    },
                    crate::tts::VoiceFile {
                        name: "bf_emma".to_owned(),
                        size: 4,
                        sha256: "stub-bf-emma".to_owned(),
                    },
                ],
                at: "2026-11-11T00:00:00Z".to_owned(),
            },
        )
        .expect("the record lands");
        std::fs::create_dir_all(models_dir.join("voices")).expect("the voice dir builds");
        std::fs::write(models_dir.join(variant.file), b"stub").expect("the model file lands");
        std::fs::write(models_dir.join("voices/af_heart.bin"), b"stub")
            .expect("the af_heart style lands");
        std::fs::write(models_dir.join("voices/bf_emma.bin"), b"stub")
            .expect("the bf_emma style lands");
        workspace.install_db_for_test(db);

        let view = workspace.voices();
        assert!(view.enabled, "[tts] enabled reads on");
        assert_eq!(view.models_dir, Some(models_dir.clone()));
        assert_eq!(view.voices, ["af_heart", "bf_emma"]);
        let snapshot = workspace.dictate_models();
        assert_eq!(
            snapshot.speaking,
            super::SpeakingStatus {
                enabled: view.enabled,
                models_dir: view.models_dir.clone(),
                voices: view.voices.clone(),
                voice: "bf_emma".to_owned(),
            },
            "the speaking status carries the voices read and the configured reply voice"
        );
        let speaking_row = snapshot
            .in_use
            .iter()
            .find(|row| row.role == crate::dictate::DictateRole::Speaking)
            .expect("the speaking row is drawn");
        assert_eq!(
            speaking_row.from,
            crate::install::ActiveFrom::Config {
                key: "speaking_model".to_owned(),
                variant: "kokoro-82m-fp16".to_owned(),
            }
        );

        let off_dir = tempfile::tempdir().expect("a temp dir");
        let mut off_config = crate::config::LoadedConfig::empty_for_test();
        off_config.tts.enabled = false;
        let (off, _updates) =
            crate::Workspace::testing_stub_with_config(off_dir.path().to_path_buf(), off_config)
                .expect("the stub builds");
        let off_rows = off.dictate_models().in_use;
        assert!(
            !off_rows.iter().any(|row| row.role == crate::dictate::DictateRole::Speaking),
            "a models read with [tts] off carries no speaking row"
        );
    }

    /// `[tts]` on with no `voice` key reads the engine's default reply voice
    /// rather than an empty value.
    #[tokio::test]
    async fn the_models_read_carries_the_default_reply_voice_when_the_voice_key_is_unset() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(dir.path().join("models").to_string_lossy().into_owned());
        config.tts.voice = None;
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");

        assert_eq!(
            workspace.dictate_models().speaking.voice,
            forge_tts::DEFAULT_VOICE,
            "an unset [tts] voice reads the engine's default rather than an empty value"
        );
    }
}
