//! Machine-local path helpers shared by forge's crates.
//!
//! Two families:
//!
//! - [`app_support_dir`] resolves forge's own machine-local data directory
//!   (`forge/` under the platform app-support base), shared by the logs, the
//!   single-instance lock and the state store.
//! - The `claude` CLI layout's joins and digests: [`projects_dir_for`] and
//!   the two config-dir keys. None of them fall back to `~/.claude` on its
//!   own: resolution lives in `forge-agent` / `forge-workspace`, which
//!   resolve each account's `config_dir` from `forge.toml` and thread the
//!   resulting `PathBuf` into every accessor that needs it, so these
//!   helpers only perform the join or the digest for a caller that already
//!   holds a `config_dir`.
//!
//! A leaf: it depends on no forge-* crate, and per the project's Hard Rule
//! 14 nothing here reads the launch directory - a path must not vary with
//! where forge started.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Why a machine-local path could not be resolved.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// None of the platform data, cache or home directories resolve.
    ///
    /// **The rendered sentence is the one every observer already shows for
    /// this failure**, kept verbatim from the sdk's `Connection` display,
    /// which wrapped it before the helper moved here: the boot warning, the
    /// workspace's dictation preflight and the browser's staging errors all
    /// print it as it stands, and a cut that relocates a helper changes no
    /// text (rule 16). [`Error::reason`] is the bare sentence for a caller
    /// that supplies its own context.
    #[error(
        "connection to claude subprocess failed: no resolvable data/cache/home dir for forge \
         app-support path"
    )]
    NoAppSupportDir,
}

impl Error {
    /// The failure's own sentence, without any display context a caller puts
    /// around it. `forge-sdk` maps this into its connection error, whose
    /// display supplies the context the sdk has always rendered.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::NoAppSupportDir => "no resolvable data/cache/home dir for forge app-support path",
        }
    }
}

/// Resolve forge's machine-local application-support directory
/// (`~/Library/Application Support/forge` on macOS,
/// `$XDG_DATA_HOME/forge` on Linux). Distinct from the `claude`
/// config dir: this holds forge's OWN per-machine state - the
/// diagnostics logs and the single-instance lock both live under
/// here, and it is never synced across machines.
///
/// # Errors
///
/// [`Error::NoAppSupportDir`] when none of `dirs::data_local_dir()`,
/// `dirs::cache_dir()`, or `dirs::home_dir()` resolve. Per the
/// project's Hard Rule #14 there is no `current_dir()` fallback - the
/// path must not vary with the launch directory.
pub fn app_support_dir() -> Result<PathBuf, Error> {
    if let Some(dir) = dirs::data_local_dir() {
        return Ok(dir.join("forge"));
    }
    if let Some(dir) = dirs::cache_dir() {
        return Ok(dir.join("forge"));
    }
    if let Some(home) = dirs::home_dir() {
        return Ok(home.join(".forge"));
    }
    Err(Error::NoAppSupportDir)
}

/// Stable hex digest of `config_dir` that keys forge's machine-local
/// per-config-dir files (the single-instance lock, the state cache).
/// Canonicalised first (best-effort) so symlinked / trailing-slash
/// variants map to one digest.
pub fn config_dir_hash(config_dir: &Path) -> String {
    let canonical = config_dir.canonicalize().unwrap_or_else(|_| config_dir.to_path_buf());
    let mut hasher = DefaultHasher::new();
    canonical.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Stable hex key for a config dir's durable store, independent of the Rust
/// release.
///
/// [`config_dir_hash`] hashes through `DefaultHasher`, whose algorithm std
/// does not promise across releases; a nightly bump would silently open a new
/// empty store and orphan every cron and subscription. The durable store
/// therefore keys on a SHA-256 of the canonicalised path. **The lock keeps
/// `config_dir_hash` on purpose**: a changed digest there would let a new
/// binary miss a running old process's lock.
pub fn config_dir_store_key(config_dir: &Path) -> String {
    let canonical = config_dir.canonicalize().unwrap_or_else(|_| config_dir.to_path_buf());
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    hex::encode(&digest[..8])
}

/// Path to a config_dir's `projects/` subdirectory. Caller passes
/// the resolved `config_dir` explicitly; this helper just performs
/// the join so the layout convention lives in one place.
pub fn projects_dir_for(config_dir: &Path) -> PathBuf {
    config_dir.join("projects")
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn projects_dir_for_appends_projects_subdir() {
        assert_eq!(projects_dir_for(Path::new("/tmp/cfg")), PathBuf::from("/tmp/cfg/projects"),);
    }

    #[test]
    fn app_support_dir_has_forge_leaf() {
        let dir = app_support_dir().expect("resolves on a normal dev machine");
        assert_eq!(dir.file_name().and_then(|s| s.to_str()), Some("forge"));
    }

    /// The failure renders the sentence callers have always shown, and the
    /// bare reason stays available for a caller that adds its own context.
    /// **The text is pinned because the helper moved between crates**: a
    /// relocating cut that shortens a user-visible sentence has changed
    /// behaviour, and this is the guard that says so.
    #[test]
    fn the_app_support_error_renders_the_sentence_callers_have_always_shown() {
        assert_eq!(
            Error::NoAppSupportDir.to_string(),
            "connection to claude subprocess failed: no resolvable data/cache/home dir for forge \
             app-support path",
        );
        assert_eq!(
            Error::NoAppSupportDir.reason(),
            "no resolvable data/cache/home dir for forge app-support path",
        );
    }

    #[test]
    fn config_dir_hash_is_deterministic_and_hex() {
        let path = Path::new("/tmp/forge-config-dir-hash-fixture");
        let first = config_dir_hash(path);
        assert_eq!(first, config_dir_hash(path), "same config dir hashes identically");
        assert_eq!(first.len(), 16, "digest is 16 hex chars");
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()), "digest is hex: {first}");
    }

    #[test]
    fn config_dir_hash_differs_across_config_dirs() {
        assert_ne!(
            config_dir_hash(Path::new("/tmp/forge-config-dir-hash-a")),
            config_dir_hash(Path::new("/tmp/forge-config-dir-hash-b")),
        );
    }

    /// The store key is stable across a Rust release, so it is a digest of the
    /// path rather than a `DefaultHasher` value: the same bytes every time,
    /// fixed width, and a different key per config dir.
    #[test]
    fn the_store_key_is_a_stable_hex_digest_of_the_path() {
        let one = Path::new("/tmp/forge-store-key-a");
        let two = Path::new("/tmp/forge-store-key-b");
        assert_eq!(config_dir_store_key(one), config_dir_store_key(one), "same dir, same key");
        assert_ne!(config_dir_store_key(one), config_dir_store_key(two), "a key per config dir");
        let key = config_dir_store_key(one);
        assert_eq!(key.len(), 16, "16 hex chars, the width the lock uses: {key}");
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()), "the key is hex: {key}");
        // **Not the lock's digest.** Swapping the store key back to
        // `config_dir_hash` is the regression that orphans every row on a
        // Rust release, and it is invisible unless the two are compared.
        assert_ne!(
            key,
            config_dir_hash(one),
            "the store key is its own digest, not the lock's DefaultHasher value",
        );
    }
}
