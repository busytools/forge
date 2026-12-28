//! Materialises a built-in skill's files into a private directory the Skill
//! tool can point a session at.

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use super::BuiltinSkill;

/// The reference CLI version the materialised path is keyed by, keeping the
/// path shape `.../bundled-skills/<version>/<32 hex>/<skill>` the port's
/// probes expect.
const MATERIALISED_VERSION: &str = "2.1.280";

/// The per-process root every call materialises under, keyed by the temp base
/// so a second call for the same base rewrites the same tree.
static ROOTS: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();

/// Materialises the skill's files under
/// `<tmp>/claude-<uid>/bundled-skills/<version>/<32 hex>/<skill>` and returns
/// that directory. A skill without files has no directory.
pub fn materialise(skill: &BuiltinSkill) -> Result<Option<PathBuf>, String> {
    materialise_in(skill, &default_base())
}

/// The default temp base the reference CLI uses: `CLAUDE_CODE_TMPDIR` or
/// `/tmp`, never `TMPDIR`.
fn default_base() -> PathBuf {
    std::env::var_os("CLAUDE_CODE_TMPDIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
}

fn materialise_in(skill: &BuiltinSkill, base: &Path) -> Result<Option<PathBuf>, String> {
    if skill.files.is_empty() {
        return Ok(None);
    }
    if skill.name.is_empty() || skill.name == "." || skill.name == ".." || skill.name.contains('/')
    {
        return Err(format!(
            "Failed to materialise skill {}: refusing path {}",
            skill.name, skill.name
        ));
    }
    let root = cached_root(base)
        .map_err(|error| format!("Failed to materialise skill {}: {error}", skill.name))?;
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

/// The materialisation root for one base, created at most once per process.
fn cached_root(base: &Path) -> Result<PathBuf, String> {
    let base = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    let roots = ROOTS.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut roots) = roots.lock() else {
        return Err("could not lock the materialisation root cache".to_owned());
    };
    if let Some(root) = roots.get(&base) {
        return Ok(root.clone());
    }
    let uid = uid().map_err(|error| format!("could not determine the current user id: {error}"))?;
    let tools = base.join(format!("claude-{uid}"));
    // Whoever owns this directory owns the files the Skill tool tells the
    // model to read, so it must be ours and a real directory.
    if !vet_directory(&tools, uid) {
        return Err("the bundled-skills directory is not owned by this user".to_owned());
    }
    let root = tools.join("bundled-skills").join(MATERIALISED_VERSION).join(unique_segment());
    roots.insert(base, root.clone());
    Ok(root)
}

/// The current user's uid. `unsafe_code` is forbidden, so the uid is read
/// from an existing `claude-<uid>` directory's owner when one is present, and
/// otherwise from a probe file this process creates: the kernel stamps it
/// with the effective uid.
fn uid() -> Result<u32, String> {
    static UID: OnceLock<Result<u32, String>> = OnceLock::new();
    UID.get_or_init(|| {
        let base = default_base();
        if let Some(uid) = uid_from_existing_dir(&base) {
            return Ok(uid);
        }
        probe_uid(&base).map_err(|error| format!("the uid probe could not run: {error}"))
    })
    .clone()
}

/// Reads the uid from an existing `claude-<digits>` directory in the base
/// when its name matches its owner.
fn uid_from_existing_dir(base: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let entries = std::fs::read_dir(base).ok()?;
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(digits) = name.strip_prefix("claude-") else {
            continue;
        };
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let Ok(uid) = digits.parse::<u32>() else {
            continue;
        };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() && metadata.uid() == uid {
            return Some(uid);
        }
    }
    None
}

fn probe_uid(base: &Path) -> std::io::Result<u32> {
    use std::os::unix::fs::MetadataExt;
    let probe = base.join(format!("forge-skill-uid-{}-{}", std::process::id(), unique_segment()));
    let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&probe)?;
    let uid = file.metadata().map(|metadata| metadata.uid());
    drop(file);
    let _ = std::fs::remove_file(&probe);
    uid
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
fn vet_directory(dir: &Path, expected_uid: u32) -> bool {
    match std::fs::symlink_metadata(dir) {
        Ok(_) => vet_existing(dir, expected_uid),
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
            created && vet_existing(dir, expected_uid)
        }
        Err(_) => false,
    }
}

fn vet_existing(dir: &Path, expected_uid: u32) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Ok(metadata) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return false;
    }
    if metadata.uid() != expected_uid {
        return false;
    }
    if std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).is_err() {
        return false;
    }
    let Ok(metadata) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    !metadata.file_type().is_symlink()
        && metadata.is_dir()
        && metadata.uid() == expected_uid
        && metadata.permissions().mode() & 0o777 == 0o700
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
        BuiltinSkill {
            name,
            files: TREE_FILES,
            allowed_tools: Vec::new(),
            disable_model_invocation: false,
            when_to_use: None,
            hooks: None,
        }
    }

    fn in_tempdir(skill: &BuiltinSkill) -> (tempfile::TempDir, Result<Option<PathBuf>, String>) {
        let temp = tempfile::tempdir().expect("a scratch base");
        let result = materialise_in(skill, temp.path());
        (temp, result)
    }

    #[test]
    fn a_skill_with_tree_files_materialises_a_private_tree() {
        let skill = probe_skill("probe-tree");
        let (_temp, result) = in_tempdir(&skill);
        let directory = result.expect("the skill materialises").expect("the skill carries files");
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
        let temp = tempfile::tempdir().expect("a scratch base");
        let directory =
            materialise_in(&skill, temp.path()).expect("materialises").expect("carries files");
        let target = directory.join("references/one.md");
        std::fs::write(&target, "stale").expect("stale write");
        materialise_in(&skill, temp.path()).expect("rewrites");
        assert_eq!(std::fs::read_to_string(&target).expect("rewritten"), "One\n");
    }

    #[test]
    fn a_tree_entry_that_escapes_its_directory_fails() {
        const ESCAPE_FILES: &[(&str, &str)] = &[("../outside", "x")];
        let skill = BuiltinSkill {
            name: "escape",
            files: ESCAPE_FILES,
            allowed_tools: Vec::new(),
            disable_model_invocation: false,
            when_to_use: None,
            hooks: None,
        };
        let (_temp, result) = in_tempdir(&skill);
        let message = result.expect_err("a traversal entry cannot materialise");
        assert!(
            message.starts_with("Failed to materialise skill escape: refusing path ../outside"),
            "{message}"
        );
    }

    #[test]
    fn an_absolute_tree_entry_or_dot_segment_fails() {
        const AUTHORED: &[(&str, &str)] = &[("/etc/x", "x")];
        const DOTSEG: &[(&str, &str)] = &[("references/./one.md", "x")];
        const LEADING_DOT: &[(&str, &str)] = &[("./SKILL.md", "x")];
        for files in [AUTHORED, DOTSEG, LEADING_DOT] {
            let entry = files[0].0;
            let skill = BuiltinSkill {
                name: "bad-entry",
                files,
                allowed_tools: Vec::new(),
                disable_model_invocation: false,
                when_to_use: None,
                hooks: None,
            };
            let (_temp, result) = in_tempdir(&skill);
            let message = result.expect_err("an absolute or dot entry cannot materialise");
            assert!(
                message.starts_with(&format!(
                    "Failed to materialise skill bad-entry: refusing path {entry}"
                )),
                "{message}"
            );
        }
    }

    #[test]
    fn a_skill_name_that_is_not_a_normal_component_fails() {
        const FILES: &[(&str, &str)] = &[("SKILL.md", "Body\n")];
        for name in ["../escape", "a/b", ".", ".."] {
            let skill = BuiltinSkill {
                name,
                files: FILES,
                allowed_tools: Vec::new(),
                disable_model_invocation: false,
                when_to_use: None,
                hooks: None,
            };
            let (_temp, result) = in_tempdir(&skill);
            let message = result.expect_err("an unsafe skill name cannot materialise");
            assert!(
                message.starts_with(&format!(
                    "Failed to materialise skill {name}: refusing path {name}"
                )),
                "{message}"
            );
        }
    }

    #[test]
    fn a_skill_without_files_has_no_directory() {
        const NO_FILES: &[(&str, &str)] = &[];
        let skill = BuiltinSkill {
            name: "empty",
            files: NO_FILES,
            allowed_tools: Vec::new(),
            disable_model_invocation: false,
            when_to_use: None,
            hooks: None,
        };
        let (_temp, result) = in_tempdir(&skill);
        assert!(result.expect("no files is not a failure").is_none());
    }
}
