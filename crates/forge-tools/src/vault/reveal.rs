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

use std::collections::HashMap;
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

/// One batch's slot under the root, with whether a reveal has written its
/// plaintext into it yet.
///
/// **The written flag is what tells a parked batch's slot from a finished
/// reveal's.** A parked batch's slot is empty and must survive another
/// reveal's root write; a finished reveal's plaintext is replaced by the next
/// reveal, single or batch.
#[derive(Clone, Copy)]
struct Slot {
    group: uuid::Uuid,
    written: bool,
}

/// One root a reveal wrote into, with the generation that names it and the
/// batch slots under it.
struct Root {
    path: PathBuf,
    generation: u64,
    slots: HashMap<PathBuf, Slot>,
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

    /// A private subdirectory under the session's root, for one `get` action of a
    /// batch: the card names it as that action's destination. `group` names the
    /// batch the slot belongs to, so the batch's own slots coexist while a later
    /// reveal of another batch or of a single call replaces them.
    pub fn prepare_slot(&self, group: uuid::Uuid) -> Result<Prepared, VaultToolError> {
        let mut held = self.root.lock();
        let root = self.prepare_locked(&mut held)?;
        let dir = Self::make_slot(&root.path)?;
        if let Some(held) = held.as_mut() {
            held.slots.insert(dir.clone(), Slot { group, written: false });
        }
        Ok(Prepared { path: dir, generation: root.generation })
    }

    /// Drop a slot that was prepared and will not be written (a re-prepare
    /// after an unlock, or a prepared action dropped without writing): its
    /// empty directory leaves the root and the registry, when the root it was
    /// made under is still live.
    pub fn abandon_slot(&self, prepared: &Prepared) {
        let mut held = self.root.lock();
        let Some(root) = held.as_mut() else { return };
        if root.generation != prepared.generation {
            return;
        }
        if root.slots.remove(&prepared.path).is_some() {
            discard_plaintext(&prepared.path);
        }
    }

    /// Whether `prepared` still names a live slot: the root it was made under
    /// is current and the slot is registered in it.
    pub fn is_live(&self, prepared: &Prepared) -> bool {
        let held = self.root.lock();
        held.as_ref().is_some_and(|root| {
            root.generation == prepared.generation && root.slots.contains_key(&prepared.path)
        })
    }

    fn make_slot(root: &Path) -> Result<PathBuf, VaultToolError> {
        for _ in 0..8 {
            let candidate = root.join(format!("a-{}", uuid::Uuid::new_v4().simple()));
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
            let path = std::fs::canonicalize(&candidate)
                .map_err(|error| VaultToolError::Io(format!("the reveal directory: {error}")))?;
            verify_root(&path)?;
            return Ok(path);
        }
        Err(VaultToolError::Message("the reveal directory could not be created".to_owned()))
    }

    /// Replace the previous reveal's files with `files`, each written 0600,
    /// answering their paths in the order given.
    pub fn write(&self, files: &[(String, Vec<u8>)]) -> Result<Vec<PathBuf>, VaultToolError> {
        let mut held = self.root.lock();
        let prepared = self.prepare_locked(&mut held)?;
        if let Some(root) = held.as_mut() {
            Self::replace_with_single(root, files)
        } else {
            Self::write_files(&prepared.path, files)
        }
    }

    /// **Write only into the root the card approved.** A lock between the card
    /// and the approval clears the directory; the plaintext must not land in a
    /// new one the card never named.
    ///
    /// **The destination is the root itself (a single reveal) or one private
    /// subdirectory of it (one action of a batch).** Both are verified again
    /// here: a directory swapped for a symlink or loosened in mode while the
    /// card waited is refused, never written through.
    ///
    /// **A reveal replaces the previous reveal's plaintext, never a parked
    /// batch's empty slot.** A single reveal clears the root's files and every
    /// slot a batch has already written, and leaves parked batches' prepared
    /// slots alone. A batch slot clears the root's files and every slot another
    /// batch or an earlier reveal wrote, and leaves its own batch's slots
    /// alone.
    pub fn write_at(
        &self,
        prepared: &Prepared,
        files: &[(String, Vec<u8>)],
    ) -> Result<Vec<PathBuf>, VaultToolError> {
        let mut held = self.root.lock();
        let spent = || {
            VaultToolError::Message(
                "the vault locked while the card waited; nothing was written".to_owned(),
            )
        };
        let Some(root) = held.as_mut() else { return Err(spent()) };
        if root.generation != prepared.generation {
            return Err(spent());
        }
        if prepared.path == root.path {
            verify_root(&root.path)?;
            return Self::replace_with_single(root, files);
        }
        if prepared.path.parent() != Some(root.path.as_path()) {
            return Err(spent());
        }
        let Some(slot) = root.slots.get(&prepared.path).copied() else {
            return Err(spent());
        };
        verify_root(&root.path)?;
        verify_root(&prepared.path)?;
        // Another group's finished plaintext is replaced; the batch's own
        // slots (written or prepared) stay.
        Self::drop_written_slots(root, Some(slot.group))?;
        let root_path = root.path.clone();
        let slots: Vec<PathBuf> = root.slots.keys().cloned().collect();
        Self::clear_root_entries(&root_path, &slots)?;
        // Marked written before the write, so a partial failure is still
        // cleaned up by the next reveal.
        if let Some(slot) = root.slots.get_mut(&prepared.path) {
            slot.written = true;
        }
        Self::write_files(&prepared.path, files)
    }

    /// Remove the directory and everything in it.
    pub fn clear(&self) {
        let mut held = self.root.lock();
        if let Some(root) = held.take() {
            discard_plaintext(&root.path);
        }
    }

    /// A single reveal at the root: clear the root's files and every finished
    /// batch slot, keep the prepared slots of parked batches, then write.
    fn replace_with_single(
        root: &mut Root,
        files: &[(String, Vec<u8>)],
    ) -> Result<Vec<PathBuf>, VaultToolError> {
        verify_root(&root.path)?;
        Self::drop_written_slots(root, None)?;
        let slots: Vec<PathBuf> = root.slots.keys().cloned().collect();
        Self::clear_root_entries(&root.path, &slots)?;
        Self::write_files(&root.path, files)
    }

    /// Remove the directories of every written slot outside `except_group`
    /// (all of them when `except_group` is `None`) and forget them.
    fn drop_written_slots(
        root: &mut Root,
        except_group: Option<uuid::Uuid>,
    ) -> Result<(), VaultToolError> {
        let doomed: Vec<PathBuf> = root
            .slots
            .iter()
            .filter(|(_, slot)| {
                slot.written && except_group.is_none_or(|group| slot.group != group)
            })
            .map(|(path, _)| path.clone())
            .collect();
        for path in doomed {
            root.slots.remove(&path);
            if let Err(error) = std::fs::remove_dir_all(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                return Err(VaultToolError::Io(format!(
                    "the previous reveal {}: {error}",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    /// Empty the root's own entries, keeping the slot directories the registry
    /// tracks; a directory the registry does not know is removed too.
    fn clear_root_entries(root: &Path, slots: &[PathBuf]) -> Result<(), VaultToolError> {
        let entries = std::fs::read_dir(root)
            .map_err(|error| VaultToolError::Io(format!("the reveal directory: {error}")))?;
        for entry in entries {
            let entry = entry
                .map_err(|error| VaultToolError::Io(format!("the reveal directory: {error}")))?;
            let path = entry.path();
            if slots.iter().any(|slot| slot == &path) {
                continue;
            }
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
        Ok(())
    }

    fn write_files(
        dir: &Path,
        files: &[(String, Vec<u8>)],
    ) -> Result<Vec<PathBuf>, VaultToolError> {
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
            let path = dir.join(name);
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
            *root = Some(Root { path: path.clone(), generation, slots: HashMap::new() });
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

    /// A batch reveal gets its own private subdirectory under the session's
    /// root: 0700, owned, distinct per slot, and its files 0600.
    #[test]
    fn a_batch_reveal_uses_its_own_private_subdirectory() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = RevealDir::new();
        let root = dir.prepare().expect("the root");
        let group = uuid::Uuid::new_v4();
        let first = dir.prepare_slot(group).expect("the first slot");
        let second = dir.prepare_slot(group).expect("the second slot");
        assert_eq!(first.path.parent(), Some(root.path.as_path()), "the slot sits under the root");
        assert_eq!(second.path.parent(), Some(root.path.as_path()));
        assert_ne!(first.path, second.path, "each action gets its own directory");
        assert_eq!(first.generation, root.generation);
        assert_eq!(second.generation, root.generation);

        let meta = std::fs::symlink_metadata(&first.path).expect("the slot");
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
        assert_eq!(meta.permissions().mode() & 0o777, 0o700, "the slot is private");
        assert_eq!(meta.uid(), rustix::process::geteuid().as_raw(), "the slot is ours");

        let paths = dir
            .write_at(&first, &[("password".to_owned(), b"hunter2".to_vec())])
            .expect("the reveal writes");
        assert_eq!(paths[0].parent(), Some(first.path.as_path()));
        let file = std::fs::symlink_metadata(&paths[0]).expect("the file");
        assert_eq!(file.permissions().mode() & 0o777, 0o600, "the file is private");
        assert_eq!(std::fs::read(&paths[0]).expect("the file"), b"hunter2");
    }

    /// A slot swapped for a symlink after prepare is refused at the write.
    #[test]
    fn a_batch_subdirectory_swapped_after_prepare_is_refused_at_write() {
        let dir = RevealDir::new();
        let prepared = dir.prepare_slot(uuid::Uuid::new_v4()).expect("the slot");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        std::fs::remove_dir_all(&prepared.path).expect("remove the slot");
        std::os::unix::fs::symlink(elsewhere.path(), &prepared.path).expect("symlink");

        let refused = dir
            .write_at(&prepared, &[("password".to_owned(), b"secret".to_vec())])
            .expect_err("a swapped slot is refused");
        assert!(refused.to_string().contains("symlink"), "{refused}");
        assert!(
            std::fs::read_dir(elsewhere.path()).expect("the tempdir").next().is_none(),
            "nothing was written through the symlink",
        );
    }

    /// Two batch reveals into different slots of the same batch do not
    /// replace each other.
    #[test]
    fn two_batch_reveals_do_not_replace_each_other() {
        let dir = RevealDir::new();
        let group = uuid::Uuid::new_v4();
        let first = dir.prepare_slot(group).expect("the first slot");
        let second = dir.prepare_slot(group).expect("the second slot");
        let first_paths = dir
            .write_at(&first, &[("password".to_owned(), b"one".to_vec())])
            .expect("the first write");
        let second_paths = dir
            .write_at(&second, &[("password".to_owned(), b"two".to_vec())])
            .expect("the second write");

        assert_ne!(first_paths[0].parent(), second_paths[0].parent());
        assert_eq!(std::fs::read(&first_paths[0]).expect("the first file"), b"one");
        assert_eq!(std::fs::read(&second_paths[0]).expect("the second file"), b"two");
    }

    /// **A reveal replaces the previous reveal's plaintext, single or batch,
    /// and keeps a parked batch's empty slot.** A single write clears the
    /// root's files and any finished batch slot, but leaves a slot a parked
    /// batch prepared; a later batch of another group replaces what the first
    /// wrote.
    #[test]
    fn a_single_reveal_keeps_a_parked_slot_and_replaces_written_plaintext() {
        let dir = RevealDir::new();
        let parked = dir.prepare_slot(uuid::Uuid::new_v4()).expect("the parked slot");
        let root = dir.prepare().expect("the root");

        let single = dir
            .write_at(&root, &[("password".to_owned(), b"single".to_vec())])
            .expect("the single write");
        assert!(
            parked.path.exists(),
            "a parked batch's empty slot survives another reveal's root write",
        );
        let parked_paths = dir
            .write_at(&parked, &[("password".to_owned(), b"batch".to_vec())])
            .expect("the parked slot still writes");
        assert_eq!(std::fs::read(&parked_paths[0]).expect("the slot file"), b"batch");
        assert!(!single[0].exists(), "the single reveal's file is replaced by the batch write");

        // A finished batch slot is replaced by the next single reveal.
        let next = dir
            .write_at(&root, &[("notes".to_owned(), b"next".to_vec())])
            .expect("the next single write");
        assert!(!parked.path.exists(), "the written batch slot is replaced");
        assert_eq!(std::fs::read(&next[0]).expect("the next file"), b"next");
    }

    /// A batch reveal of another group replaces the first batch's plaintext
    /// and the root's files, while keeping its own batch's slots.
    #[test]
    fn a_batch_reveal_replaces_another_groups_plaintext() {
        let dir = RevealDir::new();
        let root = dir.prepare().expect("the root");
        let single = dir
            .write_at(&root, &[("password".to_owned(), b"single".to_vec())])
            .expect("the single write");

        let first_group = uuid::Uuid::new_v4();
        let first = dir.prepare_slot(first_group).expect("the first slot");
        let first_paths = dir
            .write_at(&first, &[("password".to_owned(), b"first".to_vec())])
            .expect("the first batch write");
        assert!(!single[0].exists(), "the earlier single file is replaced");

        let second_group = uuid::Uuid::new_v4();
        let second = dir.prepare_slot(second_group).expect("the second slot");
        let second_paths = dir
            .write_at(&second, &[("password".to_owned(), b"second".to_vec())])
            .expect("the second batch write");
        assert!(!first.path.exists(), "the other batch's plaintext is replaced");
        assert_eq!(std::fs::read(&second_paths[0]).expect("the second file"), b"second");
        assert!(std::fs::read(&first_paths[0]).is_err(), "the first batch's file is gone");
    }

    /// An abandoned slot (a re-prepare after an unlock, or a refused batch)
    /// leaves the root.
    #[test]
    fn abandoning_a_slot_removes_its_directory() {
        let dir = RevealDir::new();
        let slot = dir.prepare_slot(uuid::Uuid::new_v4()).expect("the slot");
        dir.abandon_slot(&slot);
        assert!(!slot.path.exists(), "the abandoned slot is gone");
    }

    /// Clearing the root removes every batch subdirectory under it.
    #[test]
    fn clearing_the_root_removes_batch_subdirectories() {
        let dir = RevealDir::new();
        let slot = dir.prepare_slot(uuid::Uuid::new_v4()).expect("the slot");
        dir.write_at(&slot, &[("password".to_owned(), b"secret".to_vec())]).expect("write");
        let root = slot.path.parent().expect("the root").to_path_buf();

        dir.clear();

        assert!(!root.exists(), "the root is gone");
        assert!(!slot.path.exists(), "the batch subdirectory is gone with it");
    }
}
