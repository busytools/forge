//! The live roles a bench outside forge resolves: which model each role
//! runs, the engine configuration those roles describe, and the installed
//! records read off a copy of the store a running server holds.

use std::path::Path;
use std::sync::atomic::Ordering;

use forge_dictate::host::{DictateHost, DictateRole, DictateUpdate, preflight_config};
use forge_dictate::{ModelFacts, ModelSpec};
use forge_workspace::SessionSlot;
use forge_workspace::install::{ActiveModel, InstalledModel, RoleResolution, resolve_role};
use forge_workspace::store::{self, Db, dictate_models, speaking_models};
use forge_workspace::tts::SpeakingInstall;

/// Which slot a bench target runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchRole {
    Transcribing,
    Cleanup,
}

/// One model a bench can load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchTarget {
    pub file: String,
    pub role: BenchRole,
}

/// The config one target runs under: the base with the target's file in
/// its role's slot.
///
/// The spec carries no URL and no digest - a bench loads what is already
/// on disk and never fetches - and the size is the file's own, so the
/// engine's check is against the bytes that are there.
pub fn config_for(
    base: &forge_dictate::Config,
    models_dir: &Path,
    target: &BenchTarget,
) -> Result<forge_dictate::Config, forge_dictate::Error> {
    let path = models_dir.join(&target.file);
    let size = std::fs::metadata(&path)
        .map_err(|source| forge_dictate::Error::Io { path: path.clone(), source })?
        .len();
    let spec = ModelSpec {
        file: target.file.clone(),
        url: String::new(),
        size,
        sha256: None,
        facts: ModelFacts::default(),
    };

    let mut cfg = base.clone();
    // **A bench run is not the user's dictation.** Its clips would otherwise
    // land in the per-take diagnostics store - filling the shelf the bench
    // itself scores against, so every run grew its own corpus.
    cfg.diagnostics_dir = None;
    match target.role {
        BenchRole::Transcribing => cfg.asr_model = spec,
        BenchRole::Cleanup => cfg.normalizer = Some(spec),
    }
    Ok(cfg)
}

/// What the live roles run on this machine, for a bench that runs outside
/// forge.
#[derive(Debug)]
pub struct LiveRoles {
    /// The model each role runs, in role order, with where the choice came
    /// from.
    pub models: Vec<(DictateRole, ActiveModel)>,
    /// The engine configuration those roles describe, as the boot builds it.
    pub config: forge_dictate::Config,
    /// Where the weights live: the configured directory, else the platform
    /// cache directory.
    pub models_dir: std::path::PathBuf,
}

/// What one point-in-time read of the live store answers for the bench: the
/// dictation roles it measures against and the speaking install records.
#[derive(Debug)]
pub struct LiveSnapshot {
    pub roles: LiveRoles,
    pub speaking: Vec<SpeakingInstall>,
}

/// A copy of a store another process holds, removed when it goes.
struct StoreCopy(std::path::PathBuf);

impl StoreCopy {
    fn take(live: &Path) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "forge-store-{}-{}.redb",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::copy(live, &path).map_err(|error| {
            format!(
                "the store at {} could not be read ({error}); has forge run with this config dir \
                 yet?",
                live.display()
            )
        })?;
        Ok(Self(path))
    }
}

impl Drop for StoreCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The bench's own host: it is not a session host, and the only seam its
/// config needs is the app-support base the caller handed it.
///
/// Lives with its one caller, [`resolved_live`]: the installed binary builds
/// no live-roles config.
struct BenchHost<'a>(&'a Path);

impl DictateHost for BenchHost<'_> {
    fn session_is_live(&self, _key: &SessionSlot) -> bool {
        false
    }

    fn app_support_dir(&self) -> Result<std::path::PathBuf, String> {
        Ok(self.0.to_path_buf())
    }

    fn emit(&self, _update: DictateUpdate) -> bool {
        false
    }
}

/// The live roles and the speaking installs, read off one copy of the store
/// so one bench run composes both from the same point in time.
///
/// redb takes an exclusive lock, so a running forge holds the live store; the
/// rows are read off a copy. On macOS the copy is an APFS clone, so it is a
/// point-in-time snapshot; a plain byte copy racing a commit can land on the
/// previous one, so these answers are the store as of the copy rather than
/// what a running forge has not yet recorded. A role whose config key names
/// a variant this machine has not installed is an error rather than a feed
/// lookup: the caller is a bench, and a bench fetches nothing.
pub fn resolved_live(config_dir: &Path, app_support: &Path) -> Result<LiveSnapshot, String> {
    let settings = &forge_workspace::install::dictate_settings(config_dir)?;
    if !settings.enabled {
        return Err("[dictate] enabled = false: dictation runs no role on this machine, so the \
                    bench has nothing to measure"
            .to_owned());
    }
    let Some(models_dir) = settings.models_dir() else {
        return Err("no models directory resolves: [dictate] models_dir is unset and there is no \
                    platform cache directory"
            .to_owned());
    };

    let live = store::path_for(app_support, config_dir);
    let copy = StoreCopy::take(&live)?;
    let db = Db::open(&copy.0).map_err(|error| {
        format!(
            "the store at {} could not be read through a copy at {}: {error}",
            live.display(),
            copy.0.display()
        )
    })?;
    let installed = dictate_models::installed(&db).map_err(|error| {
        format!("the installed models could not be read from {}: {error}", live.display())
    })?;
    let speaking = speaking_models::installed(&db).map_err(|error| {
        format!("the speaking installs could not be read from {}: {error}", live.display())
    })?;

    let mut models = Vec::new();
    for (role, pin) in settings.model_specs() {
        let configured = match role {
            DictateRole::Transcribing => settings.transcribe_model.as_deref(),
            DictateRole::Normalization => settings.cleanup_model.as_deref(),
            // The bench walks the dictate roles; speaking has its own run.
            DictateRole::Speaking => None,
        };
        match resolve_role(role, pin, configured, &installed) {
            RoleResolution::Chosen(model) => models.push((role, model)),
            RoleResolution::NeedsFeed { key, variant } => {
                return Err(format!(
                    "[dictate] {key} names {variant}, which this machine has not installed; the \
                     bench measures what a live role runs and never fetches"
                ));
            }
        }
    }

    let config = preflight_config(settings, &models, &BenchHost(app_support));
    Ok(LiveSnapshot { roles: LiveRoles { models, config, models_dir }, speaking })
}

/// The models the live roles resolve to, read by a process that is not
/// forge.
pub fn resolved_live_roles(config_dir: &Path, app_support: &Path) -> Result<LiveRoles, String> {
    resolved_live(config_dir, app_support).map(|snapshot| snapshot.roles)
}

/// The installed records, read off a copy of the store the running server
/// holds: the sweep's prune list, without touching the live redb.
pub fn installed_records(
    config_dir: &Path,
    app_support: &Path,
) -> Result<Vec<InstalledModel>, String> {
    let live = store::path_for(app_support, config_dir);
    let copy = StoreCopy::take(&live)?;
    let db = Db::open(&copy.0).map_err(|error| {
        format!(
            "the store at {} could not be read through a copy at {}: {error}",
            live.display(),
            copy.0.display()
        )
    })?;
    dictate_models::installed(&db).map_err(|error| {
        format!("the installed models could not be read from {}: {error}", live.display())
    })
}

/// The speaking install records, read off a copy of the store the running
/// server holds, without touching the live redb.
pub fn speaking_installs(
    config_dir: &Path,
    app_support: &Path,
) -> Result<Vec<SpeakingInstall>, String> {
    let live = store::path_for(app_support, config_dir);
    let copy = StoreCopy::take(&live)?;
    let db = Db::open(&copy.0).map_err(|error| {
        format!(
            "the store at {} could not be read through a copy at {}: {error}",
            live.display(),
            copy.0.display()
        )
    })?;
    speaking_models::installed(&db).map_err(|error| {
        format!("the speaking installs could not be read from {}: {error}", live.display())
    })
}

#[cfg(test)]
mod tests {
    use super::{BenchRole, BenchTarget, config_for};
    use std::path::Path;

    /// A file present on disk, so the target rules are about the rules.
    fn present(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), b"weights").unwrap();
    }

    fn target(file: &str, role: BenchRole) -> BenchTarget {
        BenchTarget { file: file.to_owned(), role }
    }

    /// The config a target runs under: the base with the target's file in
    /// its slot, no URL and no digest - the bench fetches nothing - and the
    /// size the file's own.
    #[test]
    fn a_targets_config_swaps_its_own_slot_and_leaves_the_other_alone() {
        let dir = tempfile::tempdir().unwrap();
        present(dir.path(), "candidate.gguf");
        // A base with diagnostics on, so the assertion below witnesses
        // `config_for` clearing it rather than a default that is already
        // `None`.
        let base = forge_dictate::Config {
            diagnostics_dir: Some(dir.path().join("diagnostics")),
            ..forge_dictate::Config::default()
        };

        let for_it =
            config_for(&base, dir.path(), &target("candidate.gguf", BenchRole::Transcribing))
                .expect("the file is on disk");

        assert_eq!(for_it.asr_model.file, "candidate.gguf");
        assert!(for_it.asr_model.url.is_empty(), "a bench never fetches");
        assert!(for_it.asr_model.sha256.is_none(), "no digest is published for one");
        assert_eq!(for_it.asr_model.size, 7, "the size is the bytes on disk");
        assert!(
            for_it.diagnostics_dir.is_none(),
            "a bench run must not write takes into the store it scores against"
        );
        assert_eq!(
            for_it.normalizer.as_ref().map(|spec| spec.file.clone()),
            base.normalizer.as_ref().map(|spec| spec.file.clone()),
            "the other role keeps its model"
        );

        let for_cleanup =
            config_for(&base, dir.path(), &target("candidate.gguf", BenchRole::Cleanup))
                .expect("the file is on disk");
        assert_eq!(
            for_cleanup.normalizer.as_ref().map(|spec| spec.file.as_str()),
            Some("candidate.gguf")
        );
        assert!(
            for_cleanup.diagnostics_dir.is_none(),
            "a bench run must not write takes into the store it scores against"
        );
        assert_eq!(for_cleanup.asr_model.file, base.asr_model.file);
    }

    /// A target whose file vanished between the list and the run fails
    /// naming the path rather than loading something else.
    #[test]
    fn a_target_whose_file_is_gone_fails_by_name() {
        let dir = tempfile::tempdir().unwrap();

        let err = config_for(
            &forge_dictate::Config::default(),
            dir.path(),
            &target("gone.gguf", BenchRole::Transcribing),
        )
        .expect_err("no file, no config");

        assert!(err.to_string().contains("gone.gguf"), "got: {err}");
    }
}
