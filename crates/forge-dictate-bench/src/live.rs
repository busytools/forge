//! The live roles a bench outside forge resolves: which model each role
//! runs, the engine configuration those roles describe, and the installed
//! records read off a copy of the store a running server holds.

use std::path::Path;
use std::sync::atomic::Ordering;

use forge_dictate::host::{DictateHost, DictateRole, DictateUpdate, preflight_config};
use forge_workspace::SessionSlot;
use forge_workspace::install::{ActiveModel, InstalledModel, RoleResolution, resolve_role};
use forge_workspace::store::{self, Db, dictate_models};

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
/// Lives with its one caller, [`resolved_live_roles`]: the installed binary
/// builds no live-roles config.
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

/// The models the live roles resolve to, read by a process that is not
/// forge.
///
/// redb takes an exclusive lock, so a running forge holds the live store; the
/// rows are read off a copy. On macOS the copy is an APFS clone, so it is a
/// point-in-time snapshot; a plain byte copy racing a commit can land on the
/// previous one, so these answers are the store as of the copy rather than
/// what a running engine holds mid-activation. A role whose config key names
/// a variant this machine has not installed is an error rather than a feed
/// lookup: the caller is a bench, and a bench fetches nothing.
pub fn resolved_live_roles(config_dir: &Path, app_support: &Path) -> Result<LiveRoles, String> {
    let settings = &forge_workspace::bench::dictate_settings(config_dir)?;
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

    let mut models = Vec::new();
    for (role, pin) in settings.model_specs() {
        let configured = match role {
            DictateRole::Transcribing => settings.transcribe_model.as_deref(),
            DictateRole::Normalization => settings.cleanup_model.as_deref(),
            // The bench walks the dictate roles; speaking has its own run.
            DictateRole::Speaking => None,
        };
        // The pick is read only when the key does not decide, as the boot
        // does: a row that cannot matter must not fail the bench.
        let pick = if configured.is_none() {
            dictate_models::active(&db, role).map_err(|error| {
                format!(
                    "the {} row could not be read from {}: {error}",
                    role.label(),
                    live.display()
                )
            })?
        } else {
            None
        };
        match resolve_role(role, pin, configured, &installed, pick) {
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
    Ok(LiveRoles { models, config, models_dir })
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
