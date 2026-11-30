//! The private temp directory a reveal writes its plaintext into.
//!
//! **A read answers with a path, never a value.** The value is written to a
//! file here and the tool result names the file; anything an agent read into
//! its own context would land in the transcript, which outlives the vault's
//! lock.
//!
//! The directory is per process and created lazily: a random name under the
//! platform's fixed temp constant (never `TMPDIR`, so the location cannot
//! move with the launch environment), mode 0700, checked for ownership, mode
//! and a symlink before the first write. Its files go through the attachment
//! writer's machinery - `O_NOFOLLOW`, a regular file only, no hard link, the
//! parent's descriptor path verified - at 0600.
//!
//! **Every reveal replaces the previous one**, in the same directory the card
//! named. The directory is removed on vault lock and on drop, which is a
//! session's end and the process's own. Anything a killed process leaves
//! behind sits inside the reboot-cleared temp root.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

use crate::vault::facade::{VaultToolError, write_private};

/// The platform's fixed temp root. **Not `TMPDIR`**: a launch environment
/// must not move where a plaintext lands.
#[cfg(unix)]
pub(crate) fn system_temp_root() -> &'static Path {
    Path::new("/tmp")
}

/// One root a reveal wrote into, with the generation that names it.
struct Root {
    path: PathBuf,
    generation: u64,
}

/// The directory a card names for its plaintext: the path, and the generation
/// it was made under. A lock clears the root, so a write against a spent
/// generation lands nowhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub path: PathBuf,
    pub generation: u64,
}

/// The reveal directory one vault session owns.
pub struct RevealDir {
    root: Mutex<Option<Root>>,
    /// Bumped whenever a root is made, so the destination a card approved can
    /// be told from the one the next prepare would make.
    generations: AtomicU64,
}

impl RevealDir {
    pub fn new() -> Self {
        Self { root: Mutex::new(None), generations: AtomicU64::new(0) }
    }

    /// The directory a reveal writes into, created when absent. Called before
    /// a card parks, so the card names where the plaintext will land.
    pub fn prepare(&self) -> Result<Prepared, VaultToolError> {
        let mut root = self.root.lock();
        self.prepare_locked(&mut root)
    }

    /// Replace the previous reveal's files with `files`, each written 0600,
    /// answering their paths in the order given.
    pub fn write(&self, files: &[(String, Vec<u8>)]) -> Result<Vec<PathBuf>, VaultToolError> {
        let mut held = self.root.lock();
        let prepared = self.prepare_locked(&mut held)?;
        Self::write_locked(&prepared.path, files)
    }

    /// **Write only into the root the card approved.** A lock between the card
    /// and the approval clears the directory; the plaintext must not land in a
    /// new one the card never named.
    pub fn write_at(
        &self,
        prepared: &Prepared,
        files: &[(String, Vec<u8>)],
    ) -> Result<Vec<PathBuf>, VaultToolError> {
        let held = self.root.lock();
        match held.as_ref() {
            Some(root) if root.generation == prepared.generation && root.path == prepared.path => {
                // **The root is re-checked at the write, not only when the
                // card parked.** A directory swapped for a symlink or
                // loosened in mode while the card waited is refused, never
                // written through.
                verify_root(&root.path)?;
                Self::write_locked(&root.path, files)
            }
            _ => Err(VaultToolError::Message(
                "the vault locked while the card waited; nothing was written".to_owned(),
            )),
        }
    }

    /// Remove the directory and everything in it.
    pub fn clear(&self) {
        let mut held = self.root.lock();
        if let Some(root) = held.take() {
            discard_plaintext(&root.path);
        }
    }

    fn write_locked(
        root: &Path,
        files: &[(String, Vec<u8>)],
    ) -> Result<Vec<PathBuf>, VaultToolError> {
        // The directory the card named is emptied rather than a second one
        // created: a plaintext never outlives the call that wrote it by more
        // than the next one.
        let entries = std::fs::read_dir(root)
            .map_err(|error| VaultToolError::Io(format!("the reveal directory: {error}")))?;
        for entry in entries {
            let entry = entry
                .map_err(|error| VaultToolError::Io(format!("the reveal directory: {error}")))?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|error| VaultToolError::Io(format!("the reveal directory: {error}")))?;
            let removed = if metadata.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            removed.map_err(|error| {
                VaultToolError::Io(format!("the previous reveal {}: {error}", path.display()))
            })?;
        }
        let mut paths = Vec::with_capacity(files.len());
        for (name, bytes) in files {
            if name.is_empty()
                || name.contains('/')
                || name.contains('\\')
                || name == "."
                || name == ".."
            {
                return Err(VaultToolError::Message(format!(
                    "the reveal file name '{name}' is not a plain name"
                )));
            }
            let path = root.join(name);
            write_private(&path, bytes)?;
            paths.push(path);
        }
        Ok(paths)
    }

    fn prepare_locked(&self, root: &mut Option<Root>) -> Result<Prepared, VaultToolError> {
        if let Some(held) = root.as_ref() {
            match std::fs::symlink_metadata(&held.path) {
                Ok(_) => {
                    // A directory swapped for a symlink or loosened since it
                    // was made is refused, never written through.
                    verify_root(&held.path)?;
                    return Ok(Prepared { path: held.path.clone(), generation: held.generation });
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => *root = None,
                Err(error) => {
                    return Err(VaultToolError::Io(format!("the reveal directory: {error}")));
                }
            }
        }
        for _ in 0..8 {
            let candidate =
                system_temp_root().join(format!("forge-vault-{}", uuid::Uuid::new_v4().simple()));
            match rustix::fs::mkdir(&candidate, rustix::fs::Mode::from_bits_truncate(0o700)) {
                Ok(()) => {}
                Err(rustix::io::Errno::EXIST) => continue,
                Err(error) => {
                    return Err(VaultToolError::Io(format!(
                        "the reveal directory: {}",
                        std::io::Error::from_raw_os_error(error.raw_os_error())
                    )));
                }
            }
            // Canonical, so the path a card names and the path the writer's
            // descriptor check compares are the same string.
            let path = std::fs::canonicalize(&candidate)
                .map_err(|error| VaultToolError::Io(format!("the reveal directory: {error}")))?;
            verify_root(&path)?;
            let generation = self.generations.fetch_add(1, Ordering::SeqCst) + 1;
            *root = Some(Root { path: path.clone(), generation });
            return Ok(Prepared { path, generation });
        }
        Err(VaultToolError::Message("the reveal directory could not be created".to_owned()))
    }
}

impl Default for RevealDir {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RevealDir {
    fn drop(&mut self) {
        if let Some(root) = self.root.get_mut().take() {
            discard_plaintext(&root.path);
        }
    }
}

/// Remove a forge-made plaintext, file or directory, answering whether it is
/// gone.
///
/// **A cleanup that fails is forge's own problem**: the plaintext is still on
/// disk, and a silent `let _` is the one way nobody learns it is there. A
/// path already gone is the outcome asked for, not a failure.
pub(crate) fn discard_plaintext(path: &Path) -> bool {
    let removed = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
        Err(error) => Err(error),
    };
    match removed {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => {
            tracing::warn!(
                event_name = "vault_plaintext_cleanup_failed",
                path = %path.display(),
                %error,
                "a vault plaintext could not be removed"
            );
            false
        }
    }
}

/// Whether `path` is a real directory, owned by this user, mode 0700.
pub(crate) fn verify_root(path: &Path) -> Result<(), VaultToolError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| VaultToolError::Io(format!("the reveal directory: {error}")))?;
    if metadata.file_type().is_symlink() {
        return Err(VaultToolError::Message(format!(
            "the reveal directory {} is a symlink; refusing to write",
            path.display()
        )));
    }
    if !metadata.is_dir() {
        return Err(VaultToolError::Message(format!(
            "the reveal directory {} is not a directory",
            path.display()
        )));
    }
    if metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(VaultToolError::Message(format!(
            "the reveal directory {} is not owned by this user; refusing to write",
            path.display()
        )));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode != 0o700 {
        return Err(VaultToolError::Message(format!(
            "the reveal directory {} is not private (mode {mode:o}); refusing to write",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    /// A reveal lands as a 0600 file inside a 0700 directory under the
    /// platform's fixed temp root - not `TMPDIR`, so the location cannot move
    /// with the launch environment.
    #[test]
    fn a_reveal_writes_0600_files_inside_a_0700_private_root() {
        let dir = RevealDir::new();
        let paths =
            dir.write(&[("password".to_owned(), b"hunter2".to_vec())]).expect("the reveal writes");

        assert_eq!(paths.len(), 1);
        let root = paths[0].parent().expect("the file has a parent");
        let temp_root = std::fs::canonicalize(system_temp_root()).expect("the temp root");
        assert!(
            root.starts_with(&temp_root),
            "{} is under {}",
            root.display(),
            temp_root.display()
        );
        let root_meta = std::fs::symlink_metadata(root).expect("the root");
        assert!(root_meta.is_dir() && !root_meta.file_type().is_symlink());
        assert_eq!(root_meta.permissions().mode() & 0o777, 0o700, "the root is private");
        assert_eq!(root_meta.uid(), rustix::process::geteuid().as_raw(), "the root is ours");
        let file_meta = std::fs::symlink_metadata(&paths[0]).expect("the file");
        assert!(file_meta.is_file() && !file_meta.file_type().is_symlink());
        assert_eq!(file_meta.permissions().mode() & 0o777, 0o600, "the file is private");
        assert_eq!(std::fs::read(&paths[0]).expect("the file reads"), b"hunter2");
    }

    /// A new reveal replaces the previous files in the same directory the
    /// card named, so a plaintext never outlives the call that wrote it by
    /// more than the next one.
    #[test]
    fn a_second_reveal_replaces_the_first_files() {
        let dir = RevealDir::new();
        let first = dir.write(&[("password".to_owned(), b"first".to_vec())]).expect("write");
        let second = dir.write(&[("notes".to_owned(), b"second".to_vec())]).expect("write");

        assert_eq!(first[0].parent(), second[0].parent(), "the card's destination is reused");
        assert!(!first[0].exists(), "the previous reveal's file is gone");
        assert_eq!(std::fs::read(&second[0]).expect("the new file"), b"second");
    }

    /// **A write against a spent generation is refused.** A lock clears the
    /// root, and the card's approved destination must not silently become a
    /// new directory.
    #[test]
    fn a_write_into_a_spent_generation_is_refused() {
        let dir = RevealDir::new();
        let prepared = dir.prepare().expect("prepared");
        dir.clear();

        let refused = dir
            .write_at(&prepared, &[("password".to_owned(), b"x".to_vec())])
            .expect_err("the root is gone");

        assert!(refused.to_string().contains("vault locked"), "{refused}");
        assert!(!prepared.path.exists(), "nothing was written under the spent root");
    }

    /// A lock clears the directory, so a plaintext written for an approved
    /// read does not survive the session it was approved under.
    #[test]
    fn clearing_removes_the_root_and_its_files() {
        let dir = RevealDir::new();
        let paths = dir.write(&[("password".to_owned(), b"secret".to_vec())]).expect("write");
        let root = paths[0].parent().expect("a parent").to_path_buf();

        dir.clear();

        assert!(!root.exists(), "the root is gone");
    }

    /// A session's end and the process's own both drop the directory; the
    /// files go with it.
    #[test]
    fn dropping_the_dir_removes_it() {
        let paths = {
            let dir = RevealDir::new();
            dir.write(&[("password".to_owned(), b"secret".to_vec())]).expect("write")
        };
        let root = paths[0].parent().expect("a parent");
        assert!(!root.exists(), "dropping the directory removed it");
    }

    /// The directory is checked before a write: a symlink or a directory that
    /// is not ours and private is refused rather than written through.
    #[test]
    fn the_root_check_refuses_a_symlink_and_a_loose_mode() {
        let outer = tempfile::tempdir().expect("tempdir");

        let link = outer.path().join("link");
        std::os::unix::fs::symlink(outer.path(), &link).expect("the symlink");
        let refused = verify_root(&link).expect_err("a symlink is refused");
        assert!(refused.to_string().contains("symlink"), "{refused}");

        let loose = outer.path().join("loose");
        std::fs::create_dir(&loose).expect("the dir");
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let refused = verify_root(&loose).expect_err("a 0755 directory is refused");
        assert!(refused.to_string().contains("not private"), "{refused}");
    }

    /// The temp root is the platform's fixed constant, not the environment's.
    #[test]
    fn the_temp_root_is_the_platform_constant_not_tmpdir() {
        assert_eq!(system_temp_root(), std::path::Path::new("/tmp"));
    }

    #[derive(Clone, Default)]
    struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// **A cleanup that fails is forge's own problem, said out loud.** A path
    /// already gone is the outcome asked for; a removal that fails warns with
    /// the path and the error, because a silent `let _` is the one way nobody
    /// learns the plaintext is still on disk.
    #[test]
    fn a_failed_cleanup_warns_with_its_path_and_error() {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::INFO)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let gone = std::path::Path::new("/tmp/forge-not-a-real-reveal-root-8d1f0a");
        assert!(discard_plaintext(gone), "a path already gone is success");
        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        assert!(log.is_empty(), "a gone path says nothing: {log}");

        let outer = tempfile::tempdir().expect("tempdir");
        let held = outer.path().join("held");
        std::fs::create_dir(&held).expect("the dir");
        std::fs::write(held.join("plaintext"), b"secret").expect("the file");
        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o500)).expect("mode");
        let removed = discard_plaintext(&held);
        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o700)).expect("restore");

        assert!(!removed, "a removal that fails answers false");
        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        assert!(log.contains("vault_plaintext_cleanup_failed"), "{log}");
        assert!(log.contains("held"), "the warning names the path: {log}");
        assert!(log.contains("denied"), "the warning carries the error: {log}");
    }

    /// The session's clear() goes through the same helper: a root that cannot
    /// be removed warns instead of vanishing into a debug line.
    #[test]
    fn clearing_a_root_that_cannot_be_removed_warns() {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::INFO)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let dir = RevealDir::new();
        let prepared = dir.prepare().expect("the root");
        dir.write_at(&prepared, &[("password".to_owned(), b"secret".to_vec())])
            .expect("the plaintext lands");
        std::fs::set_permissions(&prepared.path, std::fs::Permissions::from_mode(0o500))
            .expect("mode");
        dir.clear();
        std::fs::set_permissions(&prepared.path, std::fs::Permissions::from_mode(0o700))
            .expect("restore");
        let _ = std::fs::remove_dir_all(&prepared.path);

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        assert!(log.contains("vault_plaintext_cleanup_failed"), "{log}");
    }

    /// A file name that is not a plain name is refused rather than joined
    /// into the root.
    #[test]
    fn a_reveal_file_name_must_be_a_plain_name() {
        let dir = RevealDir::new();
        for name in ["", "..", "a/b", "a\\b"] {
            let refused = dir
                .write(&[(name.to_owned(), b"x".to_vec())])
                .expect_err(&format!("'{name}' is refused"));
            assert!(refused.to_string().contains("not a plain name"), "{name}: {refused}");
        }
    }

    /// **The approved destination is re-checked at the write itself.**
    /// `prepare` verified the root before the card parked; a root swapped for
    /// a symlink in the window between the prepare and the approved write
    /// must be refused, not written through.
    #[test]
    fn the_approved_destination_is_refused_when_swapped_after_prepare() {
        let dir = RevealDir::new();
        let prepared = dir.prepare().expect("the root");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        std::fs::remove_dir_all(&prepared.path).expect("remove the root");
        std::os::unix::fs::symlink(elsewhere.path(), &prepared.path).expect("symlink");

        let refused = dir
            .write_at(&prepared, &[("password".to_owned(), b"secret".to_vec())])
            .expect_err("a swapped root is refused at the approved write");
        assert!(refused.to_string().contains("symlink"), "{refused}");
        assert!(
            std::fs::read_dir(elsewhere.path()).expect("the tempdir").next().is_none(),
            "nothing was written through the symlink",
        );
    }

    /// **The cached root is re-checked on every write.** A root that vanished
    /// is remade; one swapped for a symlink is refused rather than written
    /// through.
    #[test]
    fn a_cached_root_is_remade_when_gone_and_refused_when_swapped() {
        let dir = RevealDir::new();
        let first = dir.write(&[("password".to_owned(), b"a".to_vec())]).expect("write");
        let root = first[0].parent().expect("a parent").to_path_buf();
        std::fs::remove_dir_all(&root).expect("remove the root");

        let second =
            dir.write(&[("password".to_owned(), b"b".to_vec())]).expect("a new root is made");
        assert_ne!(second[0].parent(), Some(root.as_path()), "the vanished root is not reused");

        let swapped = second[0].parent().expect("a parent").to_path_buf();
        let elsewhere = tempfile::tempdir().expect("tempdir");
        std::fs::remove_dir_all(&swapped).expect("remove the root");
        std::os::unix::fs::symlink(elsewhere.path(), &swapped).expect("symlink");
        let refused = dir
            .write(&[("password".to_owned(), b"c".to_vec())])
            .expect_err("a swapped root is refused");
        assert!(refused.to_string().contains("symlink"), "{refused}");
    }
}
