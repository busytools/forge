//! Materialises a built-in skill's files into a private directory the Skill
//! tool can point a session at.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::OnceLock;

use super::BuiltinSkill;

/// The reference CLI version the materialised path is keyed by, keeping the
/// path shape `.../bundled-skills/<version>/<32 hex>/<skill>` the port's
/// probes expect.
const MATERIALISED_VERSION: &str = "2.1.280";

/// The per-process root every call in this process materialises under, so a
/// second call rewrites the same tree.
static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Materialises the skill's files under
/// `<tmp>/claude-<uid>/bundled-skills/<version>/<32 hex>/<skill>` and returns
/// that directory. A skill without files has no directory.
pub fn materialise(skill: &BuiltinSkill) -> Result<Option<PathBuf>, String> {
    if skill.files.is_empty() {
        return Ok(None);
    }
    let root = ROOT.get_or_init(|| {
        // The reference's per-process temp root: CLAUDE_CODE_TMPDIR or /tmp,
        // never TMPDIR.
        let base = std::env::var_os("CLAUDE_CODE_TMPDIR")
            .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
        let base = base.canonicalize().unwrap_or(base);
        let uid = uid()?;
        let tools = base.join(format!("claude-{uid}"));
        // Whoever owns this directory owns the files the Skill tool tells the
        // model to read, so it must be ours and a real directory.
        if !vet_directory(&tools) {
            return None;
        }
        let hash = unique_segment();
        Some(tools.join("bundled-skills").join(MATERIALISED_VERSION).join(hash))
    });
    let Some(root) = root else {
        return Err(format!(
            "Failed to materialise skill {}: the bundled-skills directory is not owned by this user",
            skill.name
        ));
    };
    let directory = root.join(skill.name);
    for (relative, content) in skill.files {
        if relative.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
            return Err(format!(
                "Failed to materialise skill {}: refusing path {relative}",
                skill.name
            ));
        }
        let target = directory.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent).map_err(
                |error| {
                    format!(
                        "Failed to materialise skill {} at {}: {error}",
                        skill.name,
                        parent.display()
                    )
                },
            )?;
        }
        let bytes = content.as_bytes();
        if std::fs::read(&target).is_ok_and(|existing| existing == bytes) {
            continue;
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&target)
            .map_err(|error| {
                format!(
                    "Failed to materialise skill {} at {}: {error}",
                    skill.name,
                    target.display()
                )
            })?;
        file.write_all(bytes).map_err(|error| {
            format!("Failed to materialise skill {} at {}: {error}", skill.name, target.display())
        })?;
    }
    Ok(Some(directory))
}

/// The current user's uid. `unsafe_code` is forbidden, so the uid is read
/// from a file this process creates: the kernel stamps it with the effective
/// uid.
fn uid() -> Option<u32> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    static UID: OnceLock<Option<u32>> = OnceLock::new();
    *UID.get_or_init(|| {
        let base = std::env::var_os("CLAUDE_CODE_TMPDIR")
            .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
        let base = base.canonicalize().unwrap_or(base);
        let probe =
            base.join(format!("forge-skill-uid-{}-{}", std::process::id(), unique_segment()));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&probe)
            .ok()?;
        let uid = file.metadata().ok().map(|metadata| metadata.uid());
        drop(file);
        let _ = std::fs::remove_file(&probe);
        uid
    })
}

/// A 32-hex random segment standing in for a UUID v4 simple form. The keys
/// come from `RandomState`'s OS-seeded hasher; the process id, a counter and
/// the clock keep two calls apart.
fn unique_segment() -> String {
    use std::fmt::Write as _;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let mut segment = String::with_capacity(32);
    for round in 0..2u64 {
        let state = std::collections::hash_map::RandomState::new();
        let mut hasher = state.build_hasher();
        hasher.write_u32(std::process::id());
        hasher.write_u64(sequence);
        hasher.write_u128(nanos);
        hasher.write_u64(round);
        let _ = write!(segment, "{:016x}", hasher.finish());
    }
    segment
}

/// The directory must be owned by this user and must not be a symlink; it is
/// created 0700 when absent.
fn vet_directory(dir: &std::path::Path) -> bool {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::symlink_metadata(dir) {
        Ok(_) => vet_existing(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // The parent must resolve to a directory. A symlinked parent is
            // allowed because `/tmp` is one on macOS; the created directory is
            // re-checked for owner and mode so a directory created between the
            // stat and the create is refused.
            let parent_ok = dir
                .parent()
                .is_none_or(|parent| std::fs::metadata(parent).is_ok_and(|meta| meta.is_dir()));
            let created = parent_ok
                && std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).is_ok();
            created && vet_existing(dir)
        }
        Err(_) => false,
    }
}

fn vet_existing(dir: &std::path::Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Ok(metadata) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return false;
    }
    let Some(expected) = uid() else {
        return false;
    };
    if metadata.uid() != expected {
        return false;
    }
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const TREE_FILES: &[(&str, &str)] = &[
        ("SKILL.md", "---\nname: probe-tree\ndescription: Probe tree\n---\nBody\n"),
        ("references/one.md", "One\n"),
        ("scripts/run.sh", "#!/bin/sh\necho hi\n"),
    ];

    fn probe_skill(name: &'static str) -> BuiltinSkill {
        BuiltinSkill { name, files: TREE_FILES }
    }

    #[test]
    fn a_skill_with_tree_files_materialises_a_private_tree() {
        let skill = probe_skill("probe-tree");
        let directory =
            materialise(&skill).expect("the skill materialises").expect("the skill carries files");
        assert!(directory.ends_with("probe-tree"), "{}", directory.display());
        let path = directory.to_string_lossy();
        assert!(path.contains("/bundled-skills/2.1.280/"), "{path}");
        for (relative, content) in TREE_FILES {
            let target = directory.join(relative);
            assert_eq!(
                std::fs::read_to_string(&target).expect("the file is written"),
                *content,
                "{}",
                target.display()
            );
            let metadata = std::fs::metadata(&target).expect("metadata");
            assert_eq!(
                metadata.permissions().mode() & 0o777,
                0o600,
                "{} is private to the user",
                target.display()
            );
        }
        let references = directory.join("references");
        let metadata = std::fs::metadata(&references).expect("directory metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn a_stale_tree_is_rewritten_with_the_current_bytes() {
        let skill = probe_skill("probe-stale");
        let directory = materialise(&skill).expect("materialises").expect("carries files");
        let target = directory.join("references/one.md");
        std::fs::write(&target, "stale").expect("stale write");
        materialise(&skill).expect("rewrites");
        assert_eq!(std::fs::read_to_string(&target).expect("rewritten"), "One\n");
    }

    #[test]
    fn a_tree_entry_that_escapes_its_directory_fails() {
        const ESCAPE_FILES: &[(&str, &str)] = &[("../outside", "x")];
        let skill = BuiltinSkill { name: "escape", files: ESCAPE_FILES };
        let message = materialise(&skill).expect_err("a traversal entry cannot materialise");
        assert!(
            message.starts_with("Failed to materialise skill escape: refusing path ../outside"),
            "{message}"
        );
    }

    #[test]
    fn a_skill_without_files_has_no_directory() {
        const NO_FILES: &[(&str, &str)] = &[];
        let skill = BuiltinSkill { name: "empty", files: NO_FILES };
        assert!(materialise(&skill).expect("no files is not a failure").is_none());
    }
}
