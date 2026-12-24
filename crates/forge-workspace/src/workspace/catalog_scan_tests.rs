use super::*;
use crate::protocol::Command;
use forge_agent::client::SessionLaunchSettings;
use std::fs;
use tempfile::tempdir;

const ORCHESTRATOR_UUID: &str = "00000000-0000-4000-8000-000000000001";
const THREAD_UUID: &str = "00000000-0000-4000-8000-000000000002";

/// One project rooted inside the tempdir plus a transcript whose
/// head carries that cwd, so the scan groups the session under the
/// project's key the same way boot did.
fn scan_fixture_dir() -> tempfile::TempDir {
    let dir = tempdir().expect("tempdir");
    let project_path = dir.path().join("proj");
    fs::create_dir_all(&project_path).expect("project dir");
    let project_path = project_path.display().to_string();
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("proj", &project_path, Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    write_session_fixture(dir.path(), &project_path, ORCHESTRATOR_UUID, None);
    dir
}

fn write_session_fixture(
    config_dir: &std::path::Path,
    project_path: &str,
    session_id: &str,
    tag: Option<&str>,
) {
    let key = forge_userdata::catalog::scan::project_key_for_directory(Some(project_path));
    let project_dir = config_dir.join("projects").join(key);
    fs::create_dir_all(&project_dir).expect("project dir");
    let mut body = format!(
        "{{\"type\":\"user\",\"timestamp\":\"2026-09-05T00:00:00.000Z\",\"cwd\":\"{project_path}\",\"message\":{{\"content\":\"opening prompt\"}}}}\n"
    );
    if let Some(tag) = tag {
        body = format!(
            "{body}{{\"type\":\"tag\",\"tag\":\"{tag}\",\"sessionId\":\"{session_id}\"}}\n"
        );
    }
    fs::write(project_dir.join(format!("{session_id}.jsonl")), body).expect("write jsonl");
}

/// A project directory that does not exist yet under a symlinked
/// ancestor keys the same at record time as at load: a connected
/// session lands under the loaded project's cached key, not one
/// re-derived from the raw cwd. Before the lookup,
/// `record_connected_session` hashed the raw symlink path while
/// `list_projects` read the canonicalized loaded key, so the recorded
/// row vanished from the project's session list.
#[tokio::test]
async fn a_connected_session_for_a_symlinked_missing_project_lands_under_the_loaded_key() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().expect("tempdir");
    let real = dir.path().join("real");
    fs::create_dir_all(&real).expect("real dir");
    let link = dir.path().join("link");
    symlink(&real, &link).expect("symlink");
    let project_path = link.join("proj");
    assert!(!project_path.exists(), "the project directory is absent at load");
    let project_path = project_path.display().to_string();
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("proj", &project_path, Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));

    let cwd = workspace
        .cwd_for_session(&SessionSlot::orchestrator("Default", "proj"))
        .expect("the project's directory");
    workspace.record_connected_session(&cwd, "live-uuid", None);

    let listed = workspace
        .list_projects()
        .into_iter()
        .find(|view| view.name == "proj")
        .expect("the project");
    assert!(
        listed.sessions.iter().any(|session| session.session.as_str() == "live-uuid"),
        "the recorded session is under the loaded project key: {listed:?}",
    );

    ready_catalog(&workspace).await;
    let held = workspace.catalog_sessions_for(&cwd).expect("the catalog scan has landed");
    assert!(
        held.iter().any(|info| info.session_id == "live-uuid"),
        "the orchestrator's catalog read finds the recorded session: {held:?}",
    );

    let unclaimed = link.join("unclaimed-proj");
    let unclaimed_cwd = unclaimed.display().to_string();
    workspace.record_connected_session(&unclaimed_cwd, "unclaimed-uuid", None);
    let key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(Some(
        &unclaimed_cwd,
    )));
    let catalog = workspace.catalog.lock();
    assert!(
        catalog
            .get(&key)
            .is_some_and(|entries| entries.iter().any(|e| e.session_id == "unclaimed-uuid")),
        "a cwd no loaded project claims records under project_key_for_directory",
    );
}

/// A project configured through a dangling symlink whose target appears
/// after load keys its catalog reads, connected-session records and
/// derived documents root by the live `project_key_for_directory` key
/// (the one `transcript_dir_for` uses), while the view identity stays
/// the cached load-time key.
#[tokio::test]
async fn a_dangling_symlink_target_that_appears_keys_catalog_records_and_documents_live() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical base");
    let target = base.join("target-proj");
    let link = base.join("link-proj");
    symlink(&target, &link).expect("dangling symlink");
    assert!(!target.exists(), "the target directory is absent at load");
    let toml = format!(
        r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]
[[orgs.projects]]
name = "proj"
path = "{}"
model = "claude-sonnet-5"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        link.display()
    );
    fs::write(forge_toml_path(dir.path()), toml).expect("write forge.toml");
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let cached_key = workspace.project_key_for_name("proj").expect("the loaded project");
    let slot = SessionSlot::orchestrator("Default", "proj");
    let cwd = workspace.cwd_for_session(&slot).expect("the project's directory");
    assert_eq!(cwd, link.display().to_string());

    fs::create_dir_all(&target).expect("the symlink target appears");
    let live_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
        target.to_string_lossy().as_ref(),
    ));
    assert_ne!(
        cached_key.as_str(),
        live_key,
        "the fixture separates the load-time spelling from the live canonical key",
    );
    let transcript_key = workspace
        .transcript_dir_for(&cwd)
        .file_name()
        .expect("the transcript dir names its key")
        .to_string_lossy()
        .into_owned();
    assert_eq!(transcript_key, live_key, "transcripts key by the live canonical path");

    write_session_fixture(dir.path(), &cwd, "scanned-uuid", None);
    workspace.record_connected_session(&cwd, "live-uuid", None);
    ready_catalog(&workspace).await;

    let listed = workspace
        .list_projects()
        .into_iter()
        .find(|view| view.name == "proj")
        .expect("the project");
    assert_eq!(listed.key, cached_key, "the view key stays the load-time identity");
    for id in ["scanned-uuid", "live-uuid"] {
        assert!(
            listed.sessions.iter().any(|session| session.session.as_str() == id),
            "list_projects reads the catalog under the live key and finds {id}: {listed:?}",
        );
    }
    let held = workspace.catalog_sessions_for(&cwd).expect("the catalog scan has landed");
    for id in ["scanned-uuid", "live-uuid"] {
        assert!(
            held.iter().any(|info| info.session_id == id),
            "catalog_sessions_for finds {id} under the live key: {held:?}",
        );
    }
    assert_eq!(
        workspace.documents_root_for_session(&slot),
        Some(forge_sdk::projects_dir_for(dir.path()).join(&live_key).join("documents")),
        "the derived documents root joins the live key",
    );
}

/// A project spelled `/base/a/m/../../proj` with `a` present and `m`
/// absent at load keys as `/base/proj` once `m` appears: the catalog
/// reads, connected-session record and derived documents root all
/// follow that key, and the transcript directory agrees.
#[tokio::test]
async fn a_dotdot_remainder_whose_missing_component_appears_keys_live() {
    let dir = tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical base");
    let anchor = base.join("a");
    fs::create_dir_all(&anchor).expect("anchor dir");
    let spelled = anchor.join("m").join("..").join("..").join("proj");
    let intended = base.join("proj");
    assert!(!anchor.join("m").exists(), "the middle component is absent at load");
    let toml = format!(
        r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]
[[orgs.projects]]
name = "proj"
path = "{}"
model = "claude-sonnet-5"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        spelled.display()
    );
    fs::write(forge_toml_path(dir.path()), toml).expect("write forge.toml");
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let slot = SessionSlot::orchestrator("Default", "proj");
    let cwd = workspace.cwd_for_session(&slot).expect("the project's directory");
    assert_eq!(cwd, spelled.display().to_string());

    fs::create_dir_all(anchor.join("m")).expect("the missing component appears");
    fs::create_dir_all(&intended).expect("the intended project dir");
    let intended_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
        intended.to_string_lossy().as_ref(),
    ));
    let wrong_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
        anchor.join("proj").to_string_lossy().as_ref(),
    ));
    assert_ne!(intended_key, wrong_key, "the fixture separates the two keys");
    let transcript_key = workspace
        .transcript_dir_for(&cwd)
        .file_name()
        .expect("the transcript dir names its key")
        .to_string_lossy()
        .into_owned();
    assert_eq!(transcript_key, intended_key, "transcripts key by the resolved path");

    write_session_fixture(dir.path(), &cwd, "scanned-uuid", None);
    workspace.record_connected_session(&cwd, "live-uuid", None);
    ready_catalog(&workspace).await;

    let listed = workspace
        .list_projects()
        .into_iter()
        .find(|view| view.name == "proj")
        .expect("the project");
    for id in ["scanned-uuid", "live-uuid"] {
        assert!(
            listed.sessions.iter().any(|session| session.session.as_str() == id),
            "list_projects finds {id} under the /base/proj key: {listed:?}",
        );
    }
    let held = workspace.catalog_sessions_for(&cwd).expect("the catalog scan has landed");
    for id in ["scanned-uuid", "live-uuid"] {
        assert!(
            held.iter().any(|info| info.session_id == id),
            "catalog_sessions_for finds {id} under the /base/proj key: {held:?}",
        );
    }
    assert_eq!(
        workspace.documents_root_for_session(&slot),
        Some(forge_sdk::projects_dir_for(dir.path()).join(&intended_key).join("documents")),
        "the derived documents root joins the /base/proj key",
    );
}

/// A spawn does not park on the background catalog scan. It reaches
/// the pool immediately against an unloaded catalog, keyed by an id
/// forge minted rather than the orchestrator transcript that catalog holds -
/// the store is the resume source now, and it is empty here.
#[tokio::test]
async fn a_spawn_before_the_scan_does_not_wait_for_it() {
    let dir = scan_fixture_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_gateway_ready(true);
    workspace.seed_test_ready_account("Stargate");
    assert!(!workspace.catalog_ready(), "new_for_test leaves the scan unstarted");

    workspace
        .dispatch(Command::SpawnProject {
            project_name: "proj".to_owned(),
            launch_settings: SessionLaunchSettings::default(),
        })
        .expect("dispatch");

    let keys: Vec<String> =
        workspace.pool.lock().keys().map(forge_primitives::SessionSlot::display).collect();
    assert_eq!(keys.len(), 1, "the spawn reached the pool without waiting for the scan");
    assert_ne!(
        keys[0], ORCHESTRATOR_UUID,
        "and keys to an id forge minted, not the catalog's orchestrator transcript",
    );
}

/// The background scan swaps the catalog in and announces it: the
/// update arrives, readiness flips, and the default catalog hides
/// thread-tagged sessions exactly as the synchronous scan did.
#[tokio::test]
async fn catalog_scan_reports_loaded_and_fills_project_views() {
    let dir = scan_fixture_dir();
    write_session_fixture(
        dir.path(),
        &dir.path().join("proj").display().to_string(),
        THREAD_UUID,
        Some("forge:thread:implementer"),
    );
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let mut update_rx = workspace.subscribe_answerer();
    assert!(workspace.list_projects()[0].sessions.is_empty(), "catalog starts empty");

    workspace.start_catalog_scan();

    let update = tokio::time::timeout(Duration::from_secs(5), update_rx.recv())
        .await
        .expect("scan finishes")
        .expect("channel open");
    assert!(
        matches!(&*update.update, SessionUpdate::CatalogLoaded),
        "expected CatalogLoaded, got {update:?}"
    );
    assert!(workspace.catalog_ready());

    let projects = workspace.list_projects();
    assert_eq!(projects.len(), 1);
    assert_eq!(
        projects[0].sessions.len(),
        1,
        "thread-tagged sessions stay hidden from the default catalog"
    );
    assert_eq!(projects[0].sessions[0].session.as_str(), ORCHESTRATOR_UUID);
}

/// No spawn waits on the boot catalog scan any more: the orchestrator's
/// resume target comes from the store, so a spawn dispatched against
/// an unloaded catalog lands immediately, keyed by the project's
/// orchestrator seat slot rather than by the orchestrator transcript the
/// catalog holds.
#[tokio::test]
async fn a_spawn_does_not_wait_for_the_catalog_scan() {
    let dir = scan_fixture_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_gateway_ready(true);
    workspace.seed_test_ready_account("Stargate");
    assert!(!workspace.catalog_ready(), "new_for_test leaves the scan unstarted");

    workspace
        .dispatch(Command::SpawnProject {
            project_name: "proj".to_owned(),
            launch_settings: SessionLaunchSettings::default(),
        })
        .expect("dispatch");

    let keys: Vec<String> =
        workspace.pool.lock().keys().map(forge_primitives::SessionSlot::display).collect();
    assert_eq!(keys.len(), 1, "the spawn reached the pool without waiting for the scan");
    assert_eq!(
        keys[0], "Default/proj/orchestrator",
        "and keyed by the project's seat slot: the catalog's own transcript is not a \
             routing key, and the store this spawn reads is empty: {keys:?}",
    );
    assert_ne!(
        keys[0], ORCHESTRATOR_UUID,
        "and keys to an id forge minted, not the catalog's orchestrator transcript",
    );
}

/// The boot scan persists a tag-cache row per transcript even when
/// the config dir is reached through a symlink, and the same pass
/// prunes a seeded row whose transcript is gone - the prune is part
/// of the scan, not only of the store fn.
#[tokio::test]
async fn boot_scan_warms_the_cache_and_prunes_stale_rows() {
    let real = scan_fixture_dir();
    write_session_fixture(
        real.path(),
        &real.path().join("proj").display().to_string(),
        THREAD_UUID,
        Some("forge:thread:implementer"),
    );
    let link_dir = tempfile::tempdir().expect("tempdir");
    let link = link_dir.path().join("cfg");
    std::os::unix::fs::symlink(real.path(), &link).expect("symlink config dir");

    let workspace = Arc::new(Workspace::new_for_test(link).expect("new"));
    {
        let db = workspace.db.lock();
        crate::store::session_tags::store_all(
            db.as_ref().expect("test db present"),
            &[(
                "/gone/deleted.jsonl".to_owned(),
                forge_userdata::catalog::scan::SessionTagScan {
                    tag: None,
                    project: None,
                    scanned_len: 10,
                },
            )],
        )
        .expect("seed stale row");
    }

    workspace.start_catalog_scan();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !workspace.catalog_ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scan finishes");

    let prior = {
        let db = workspace.db.lock();
        crate::store::session_tags::load_all(db.as_ref().expect("test db present"))
            .expect("load persisted cache")
    };
    assert!(!prior.is_empty(), "the boot scan persisted cache rows");

    let after = {
        let db = workspace.db.lock();
        crate::store::session_tags::load_all(db.as_ref().expect("test db present"))
            .expect("reload cache")
    };
    assert!(!after.contains_key("/gone/deleted.jsonl"), "the boot scan pruned the stale row");
}

/// The boot scan reaches a tree through an outbound `projects`
/// symlink when that tree lives elsewhere.
#[tokio::test]
async fn boot_scan_reaches_an_outbound_projects_symlink() {
    let cfg = tempdir().expect("cfg tempdir");
    let tree = tempdir().expect("tree tempdir");
    let project_path = cfg.path().join("proj");
    fs::create_dir_all(&project_path).expect("project dir");
    let project_path = project_path.display().to_string();
    write_forge_toml(
        cfg.path(),
        "Default",
        &["Stargate"],
        "",
        &[("proj", &project_path, Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    write_session_fixture(
        tree.path(),
        &project_path,
        THREAD_UUID,
        Some("forge:thread:implementer"),
    );
    std::os::unix::fs::symlink(tree.path().join("projects"), cfg.path().join("projects"))
        .expect("outbound projects symlink");

    let workspace = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("new"));
    workspace.start_catalog_scan();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !workspace.catalog_ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scan finishes");

    let prior = {
        let db = workspace.db.lock();
        crate::store::session_tags::load_all(db.as_ref().expect("test db present"))
            .expect("load persisted cache")
    };
    let key = forge_userdata::catalog::scan::project_key_for_directory(Some(&project_path));
    let transcript_path = std::fs::canonicalize(tree.path())
        .expect("canonical tree")
        .join("projects")
        .join(&key)
        .join(format!("{THREAD_UUID}.jsonl"));
    let transcript_key = transcript_path.to_string_lossy().into_owned();
    let cached = prior.get(&transcript_key).unwrap_or_else(|| {
        panic!("the boot scan reached the external tree and cached {transcript_key}: {prior:?}")
    });
    assert_eq!(
        cached.tag.as_deref(),
        Some("forge:thread:implementer"),
        "the cached scan read the external transcript's tag: {cached:?}",
    );
}

/// An outbound symlink whose target is not named `projects` still
/// scans: the walk descends into `<root>/projects`, so a root
/// derived from the target's parent would miss the tree entirely
/// and the catalog would sit empty. The derivation falls back to
/// the config dir, whose `projects` link resolves to the tree.
#[tokio::test]
async fn boot_scan_reaches_an_outbound_tree_not_named_projects() {
    let cfg = tempdir().expect("cfg tempdir");
    let tree = tempdir().expect("tree tempdir");
    let project_path = cfg.path().join("proj");
    fs::create_dir_all(&project_path).expect("project dir");
    let project_path = project_path.display().to_string();
    write_forge_toml(
        cfg.path(),
        "Default",
        &["Stargate"],
        "",
        &[("proj", &project_path, Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    write_session_fixture(tree.path(), &project_path, ORCHESTRATOR_UUID, None);
    // The fixture writes a literal `projects` dir; the layout under
    // test is one that is NOT named that.
    fs::rename(tree.path().join("projects"), tree.path().join("sessions"))
        .expect("rename the tree to an odd name");
    std::os::unix::fs::symlink(tree.path().join("sessions"), cfg.path().join("projects"))
        .expect("outbound projects symlink to an oddly named dir");

    let workspace = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("new"));
    workspace.start_catalog_scan();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !workspace.catalog_ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scan finishes");

    let view = workspace
        .list_projects()
        .into_iter()
        .find(|view| view.name == "proj")
        .expect("the configured project");
    assert_eq!(
        view.sessions.iter().map(|s| s.session.as_str()).collect::<Vec<_>>(),
        vec![ORCHESTRATOR_UUID],
        "the session behind the oddly named link is the project's only catalog row",
    );
    let key = forge_userdata::catalog::scan::project_key_for_directory(Some(&project_path));
    let transcript_path = std::fs::canonicalize(cfg.path())
        .expect("canonical config dir")
        .join("projects")
        .join(&key)
        .join(format!("{ORCHESTRATOR_UUID}.jsonl"));
    let transcript_key = transcript_path.to_string_lossy().into_owned();
    let prior = {
        let db = workspace.db.lock();
        crate::store::session_tags::load_all(db.as_ref().expect("test db present"))
            .expect("load persisted cache")
    };
    assert!(
        prior.contains_key(&transcript_key),
        "the boot scan walked the oddly named tree and cached {transcript_key}: {prior:?}",
    );
}

/// A session recorded live before the scan lands survives the
/// scan's catalog swap: its transcript may not exist on disk yet,
/// so the disk-built map absorbs the recorded rows rather than
/// replacing them.
#[tokio::test]
async fn scan_swap_preserves_live_recorded_sessions() {
    let dir = scan_fixture_dir();
    let project_dir = dir.path().join("proj");
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));

    workspace.record_connected_session(&project_dir.display().to_string(), "live-uuid", None);
    workspace.start_catalog_scan();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !workspace.catalog_ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scan finishes");

    let sessions = &workspace.list_projects()[0].sessions;
    assert!(
        sessions.iter().any(|s| s.session.as_str() == "live-uuid"),
        "the live-recorded session survives the scan swap"
    );
    assert!(
        sessions.iter().any(|s| s.session.as_str() == ORCHESTRATOR_UUID),
        "the on-disk session is present alongside it"
    );
}

/// Live-recorded sessions keep their recorded (newest-first) order
/// at the head of the merged catalog. The Projects pane reads
/// `sessions.first()` for the row's relative time, so a reversed
/// head shows the oldest connection's recency.
#[tokio::test]
async fn scan_swap_keeps_recorded_sessions_newest_first() {
    let dir = scan_fixture_dir();
    let project_dir = dir.path().join("proj");
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));

    workspace.record_connected_session(&project_dir.display().to_string(), "live-older", None);
    workspace.record_connected_session(&project_dir.display().to_string(), "live-newer", None);
    workspace.start_catalog_scan();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !workspace.catalog_ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scan finishes");

    let sessions = &workspace.list_projects()[0].sessions;
    assert_eq!(
        sessions[0].session.as_str(),
        "live-newer",
        "the latest connection leads the project"
    );
    assert_eq!(sessions[1].session.as_str(), "live-older");
    assert_eq!(sessions[2].session.as_str(), ORCHESTRATOR_UUID);
}

/// With no tokio runtime there is no scan to await, so readiness
/// publishes immediately over an empty catalog and spawns fall
/// through to fresh instead of parking forever.
#[test]
fn start_catalog_scan_without_a_runtime_publishes_readiness() {
    let dir = scan_fixture_dir();
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("new");

    workspace.start_catalog_scan();

    assert!(workspace.catalog_ready(), "no runtime: readiness publishes immediately");
    assert!(
        workspace.list_projects()[0].sessions.is_empty(),
        "no runtime: no scan ran, the catalog stays empty"
    );
}

// ---------------------------------------------------------------
// `/resume`'s list is what `claude --resume` can find from the
// directory the seat's own resume runs in.
// ---------------------------------------------------------------

/// Run the boot catalog scan and wait for it, so the seat's read takes the
/// catalog branch rather than the directory's own.
async fn ready_catalog(workspace: &Arc<Workspace>) {
    let mut updates = workspace.subscribe_answerer();
    workspace.start_catalog_scan();
    loop {
        let update = tokio::time::timeout(std::time::Duration::from_secs(5), updates.recv())
            .await
            .expect("the scan finishes")
            .expect("the stream is open");
        if matches!(&*update.update, SessionUpdate::CatalogLoaded) {
            break;
        }
    }
    assert!(workspace.catalog_ready(), "the scan landed before the read");
}

/// Pin a transcript's mtime to a fixed second, so a test that reads the
/// newest first does not depend on the clock's granularity.
fn pin_transcript(dir: &tempfile::TempDir, project_path: &str, id: &str, secs: u64) {
    let key = forge_userdata::catalog::scan::project_key_for_directory(Some(project_path));
    let path = dir.path().join("projects").join(key).join(format!("{id}.jsonl"));
    let file = fs::File::options().write(true).open(&path).expect("open the transcript");
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .expect("pin the transcript's mtime");
}

/// An orchestrator's list is its project's own transcripts, newest first, and never
/// a thread's: an orchestrator's resume runs in the project root, where a non-git
/// thread's transcript sits too, and picking it would put the orchestrator's turns
/// into a transcript tagged for that thread.
///
/// **The newest transcript is the SECOND file written**, so a list that
/// came back in directory order passes only if it also sorts.
#[tokio::test]
async fn resume_sessions_of_an_orchestrator_are_its_projects_and_never_its_threads() {
    let dir = scan_fixture_dir();
    let project = dir.path().join("proj");
    let project_path = project.display().to_string();
    write_session_fixture(dir.path(), &project_path, "older", None);
    write_session_fixture(dir.path(), &project_path, THREAD_UUID, Some("forge:thread:alpha"));
    pin_transcript(&dir, &project_path, "older", 1_700_000_200);
    pin_transcript(&dir, &project_path, ORCHESTRATOR_UUID, 1_700_000_100);
    pin_transcript(&dir, &project_path, THREAD_UUID, 1_700_000_300);
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));

    let found = workspace.resumable_sessions(&SessionSlot::orchestrator("Default", "proj")).await;

    assert_eq!(
        found.iter().map(|info| info.session_id.as_str()).collect::<Vec<_>>(),
        ["older", ORCHESTRATOR_UUID],
        "the project's own transcripts, newest first, and never a thread's",
    );
    assert_eq!(found[1].summary, "opening prompt", "a row carries the transcript's title");
}

/// The list is the sessions a seat can JUMP BACK TO, so the one it is
/// already on is not one of them: a pick would respawn the seat onto
/// itself.
///
/// **A newer row is not the occupant**, so an exclusion that drops the
/// list's head instead of the occupant loses a real jump and fails.
#[tokio::test]
async fn resume_sessions_leave_out_the_session_the_seat_is_already_on() {
    let dir = scan_fixture_dir();
    let project = dir.path().join("proj");
    let project_path = project.display().to_string();
    write_session_fixture(dir.path(), &project_path, "newer", None);
    pin_transcript(&dir, &project_path, "newer", 1_700_000_200);
    pin_transcript(&dir, &project_path, ORCHESTRATOR_UUID, 1_700_000_100);
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let seat = SessionSlot::orchestrator("Default", "proj");
    workspace.record_session_id("Default", "proj", "orchestrator", ORCHESTRATOR_UUID);

    let found = workspace.resumable_sessions(&seat).await;

    assert_eq!(
        found.iter().map(|info| info.session_id.as_str()).collect::<Vec<_>>(),
        ["newer"],
        "the occupant goes and the newer session survives",
    );
}

/// The answer is bounded to the newest 50, which is the list a reader
/// picks from: the record is re-encoded on every seat open and reread, so
/// the payload cannot grow with the project's history. The catalog branch
/// is the one that answers an orchestrator in steady state, so that is the branch
/// the cap and the thread filter are pinned on: the newest transcript here
/// is a thread's, and it must be gone before the cap is spent.
#[tokio::test]
async fn resume_sessions_are_bounded_to_the_newest_fifty() {
    let dir = scan_fixture_dir();
    let project = dir.path().join("proj");
    let project_path = project.display().to_string();
    for n in 0..60_u64 {
        let id = format!("t{n:02}");
        write_session_fixture(dir.path(), &project_path, &id, None);
        pin_transcript(&dir, &project_path, &id, 1_700_000_000 + n);
    }
    write_session_fixture(dir.path(), &project_path, THREAD_UUID, Some("forge:thread:alpha"));
    pin_transcript(&dir, &project_path, THREAD_UUID, 1_700_000_500);
    pin_transcript(&dir, &project_path, ORCHESTRATOR_UUID, 1_699_999_999);
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    ready_catalog(&workspace).await;

    let found = workspace.resumable_sessions(&SessionSlot::orchestrator("Default", "proj")).await;

    assert!(
        found.iter().all(|info| info.session_id != THREAD_UUID),
        "a thread's transcript is never an orchestrator's jump, even as the newest row: {found:?}",
    );
    assert_eq!(found.len(), 50, "the cap is the newest fifty rows");
    assert_eq!(found[0].session_id, "t59", "the newest of the orchestrator's own orchestrators");
    assert_eq!(found[49].session_id, "t10", "and the oldest ten are the ones cut");
    assert!(
        found.iter().all(|info| info.session_id != "t09" && info.session_id != ORCHESTRATOR_UUID),
        "nothing below the fiftieth-newest is carried",
    );
}

/// A seat whose project forge has not loaded has nowhere to resume from,
/// and the list is empty rather than another project's.
#[tokio::test]
async fn resume_sessions_of_an_unloaded_project_are_empty() {
    let (workspace, _updates) = Workspace::testing_stub();
    assert!(
        workspace
            .resumable_sessions(&SessionSlot::orchestrator("TestOrg", "nothing"))
            .await
            .is_empty(),
        "no loaded project, no cwd, no list",
    );
}

/// **A session that has connected but written no turn is not a jump.**
/// The catalog mirrors every Connected - the boot spawn's own session
/// included - and that row has no transcript `claude --resume` can find;
/// offering it lands the seat on "No conversation found" (measured on the
/// dev stack). The read keeps a catalog row only when its transcript is on
/// disk, which is the branch an orchestrator takes once the boot scan has landed.
#[tokio::test]
async fn resume_sessions_leave_out_a_connected_session_with_no_transcript() {
    let dir = scan_fixture_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let seat = SessionSlot::orchestrator("Default", "proj");
    ready_catalog(&workspace).await;
    let cwd = workspace.cwd_for_session(&seat).expect("the project's directory");
    workspace.record_connected_session(&cwd, "live-only", Some("new session".to_owned()));

    let found = workspace.resumable_sessions(&seat).await;

    assert!(
        found.iter().all(|info| info.session_id != "live-only"),
        "the catalog's row has no transcript behind it: {found:?}",
    );
    assert_eq!(found.len(), 1, "and the transcript that IS there is still offered");
}

/// **A row the catalog mirrored at Connected states a placeholder title.**
/// The session it names left a transcript behind, so the row is a real
/// jump - and the picker reads the title off that transcript rather than
/// offering `new session` for the one session a reader is most likely to
/// want back.
#[tokio::test]
async fn resume_sessions_read_a_live_mirrors_title_from_its_transcript() {
    let dir = scan_fixture_dir();
    let project = dir.path().join("proj");
    let project_path = project.display().to_string();
    write_session_fixture(dir.path(), &project_path, "left-behind", None);
    pin_transcript(&dir, &project_path, "left-behind", 1_700_000_100);
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let seat = SessionSlot::orchestrator("Default", "proj");
    ready_catalog(&workspace).await;
    let cwd = workspace.cwd_for_session(&seat).expect("the project's directory");
    workspace.record_connected_session(&cwd, "left-behind", None);

    let found = workspace.resumable_sessions(&seat).await;

    let row = found
        .iter()
        .find(|info| info.session_id == "left-behind")
        .expect("a session that wrote a transcript is a jump");
    assert_eq!(
        row.summary, "opening prompt",
        "the title is the transcript's, not the mirror's placeholder",
    );
}

/// **The store is the config dir's.** Two config dirs under one
/// app-support base open side by side, each on its own file, so neither
/// collides with the other's lock-backed writer nor inherits its crons,
/// subscriptions and thread rows.
#[test]
fn each_config_dir_opens_its_own_store() {
    let dir = tempdir().expect("tempdir");
    let app_support = dir.path().join("app-support");
    let one = dir.path().join("config-one");
    let two = dir.path().join("config-two");
    // The boot creates the config dir before it opens the store, and the
    // store key is a digest of the canonical path.
    std::fs::create_dir_all(&one).expect("the first config dir");
    std::fs::create_dir_all(&two).expect("the second config dir");

    let first = open_db(&app_support, &one).expect("the first config dir's store");
    let second = open_db(&app_support, &two).expect("the second config dir's own store");

    assert_ne!(
        store_path(&app_support, &one),
        store_path(&app_support, &two),
        "the path carries the config dir, like the lock's",
    );
    assert!(store_path(&app_support, &one).is_file(), "the first store was created");
    assert!(store_path(&app_support, &two).is_file(), "and the second beside it");
    drop((first, second));
}

/// **A machine-wide store from before the split is adopted once**, and
/// only from the default config dir: a scratch or second config dir
/// booting first must not take the user's state.
#[test]
fn the_default_config_dir_adopts_the_machine_wide_store_once() {
    let dir = tempdir().expect("tempdir");
    let app_support = dir.path().join("app-support");
    std::fs::create_dir_all(&app_support).expect("the app-support dir");
    let legacy = app_support.join("db.redb");
    drop(crate::store::Db::open(&legacy).expect("a store at the old path"));
    let home_config = dirs::home_dir().expect("a home dir").join(".claude");
    let target = app_support.join("stores").join("adopted.redb");
    std::fs::create_dir_all(target.parent().expect("the stores dir")).expect("stores dir");

    let outcome = adopt_legacy_store(&app_support, &home_config, &target);

    assert!(matches!(outcome, Adoption::Settled), "the home config dir adopts");
    assert!(target.is_file(), "the default config dir took it");
    assert!(!legacy.exists(), "and the machine-wide path is empty");

    // Once: a target already present is the migration done, so a later
    // legacy file is not looked at again.
    let stray = app_support.join("db.redb");
    std::fs::write(&stray, b"not a store").expect("a stray file");
    let again = adopt_legacy_store(&app_support, &home_config, &target);
    assert!(matches!(again, Adoption::Settled), "nothing is left to do");
    assert!(stray.is_file(), "the once-guard leaves a later legacy file alone");
}

/// **A scratch config dir leaves the file alone**, and a temp dir is not
/// the default one: the adoption predicate answers for the home path and
/// nothing else.
#[test]
fn a_scratch_config_dir_leaves_the_machine_wide_store_alone() {
    let dir = tempdir().expect("tempdir");
    let app_support = dir.path().join("app-support");
    std::fs::create_dir_all(&app_support).expect("the app-support dir");
    let legacy = app_support.join("db.redb");
    drop(crate::store::Db::open(&legacy).expect("a store at the old path"));
    let scratch = dir.path().join("scratch-config");
    let target = app_support.join("stores").join("scratch.redb");
    std::fs::create_dir_all(target.parent().expect("the stores dir")).expect("stores dir");

    let outcome = adopt_legacy_store(&app_support, &scratch, &target);

    assert!(matches!(outcome, Adoption::Settled), "a scratch dir has nothing to adopt");
    assert!(legacy.is_file(), "the user's store stays where it is");
    assert!(!target.exists(), "and no copy was made");
    assert!(!is_default_config_dir(&scratch), "a temp dir is not the default config dir");
    assert!(
        is_default_config_dir(&dirs::home_dir().expect("a home dir").join(".claude")),
        "the home directory's .claude is",
    );
}

/// **A store another process holds defers the boot rather than hiding
/// it.** Opening a fresh store would make the next boot see a target and
/// never look again, stranding every row; memory-only leaves the retry
/// for the next boot.
#[test]
fn a_machine_wide_store_in_use_defers_the_boot() {
    let dir = tempdir().expect("tempdir");
    let app_support = dir.path().join("app-support");
    std::fs::create_dir_all(&app_support).expect("the app-support dir");
    let legacy = app_support.join("db.redb");
    let held = crate::store::Db::open(&legacy).expect("a store at the old path");
    let home_config = dirs::home_dir().expect("a home dir").join(".claude");
    let target = app_support.join("stores").join("adopted.redb");
    std::fs::create_dir_all(target.parent().expect("the stores dir")).expect("stores dir");

    let outcome = adopt_legacy_store(&app_support, &home_config, &target);

    assert!(matches!(outcome, Adoption::Deferred), "a held store defers the boot");
    assert!(!target.exists(), "nothing was moved in");
    assert!(legacy.is_file(), "and the owner still has its file where it was");
    drop(held);
}

/// **The boot adopts through `open_db` itself**, not only through the
/// helper: the home config dir's first boot moves the legacy store in
/// and opens it. Wiring the adoption out of `open_db` would create a
/// fresh target first, and every later boot would never look again.
#[test]
fn open_db_adopts_the_machine_wide_store_for_the_home_config_dir() {
    let dir = tempdir().expect("tempdir");
    let app_support = dir.path().join("app-support");
    std::fs::create_dir_all(&app_support).expect("the app-support dir");
    let legacy = app_support.join("db.redb");
    {
        // A row in the legacy store, so the read below proves the DATA
        // moved and not just the file: a remove-file-and-open-fresh
        // would pass a file-existence check.
        let old = crate::store::Db::open(&legacy).expect("a store at the old path");
        crate::store::cron_names::put(
            &old,
            "p-adopt",
            &forge_primitives::cron::CronName {
                cron_id: "c1".to_owned(),
                description: Some("Morning summary".to_owned()),
            },
            std::time::SystemTime::now(),
        )
        .expect("seed a row in the legacy store");
    }
    let home_config = dirs::home_dir().expect("a home dir").join(".claude");
    // The boot creates the config dir before opening the store; a runner
    // without one gets an empty directory this test never writes into.
    std::fs::create_dir_all(&home_config).expect("the home config dir");

    let opened = open_db(&app_support, &home_config).expect("the adopted store opens");

    assert!(!legacy.exists(), "the machine-wide file moved");
    assert!(store_path(&app_support, &home_config).is_file(), "into this config dir's own store");
    let rows = crate::store::cron_names::for_uuids(&opened, &["p-adopt"]).expect("read");
    assert_eq!(
        rows.get("p-adopt").and_then(|name| name.description.as_deref()),
        Some("Morning summary"),
        "the adopted store carries the legacy store's rows",
    );
    drop(opened);
}

/// **A held store defers the boot at the `open_db` boundary too**: no
/// fresh target is created, so the next boot can still adopt the legacy
/// file instead of finding a target and never looking again.
#[test]
fn open_db_leaves_no_target_when_the_legacy_store_is_held() {
    let dir = tempdir().expect("tempdir");
    let app_support = dir.path().join("app-support");
    std::fs::create_dir_all(&app_support).expect("the app-support dir");
    let legacy = app_support.join("db.redb");
    let held = crate::store::Db::open(&legacy).expect("a store at the old path");
    let home_config = dirs::home_dir().expect("a home dir").join(".claude");
    std::fs::create_dir_all(&home_config).expect("the home config dir");

    let opened = open_db(&app_support, &home_config);

    assert!(opened.is_none(), "the boot runs without durable state this run");
    assert!(
        !store_path(&app_support, &home_config).exists(),
        "and creates no target that would hide the legacy file for good",
    );
    assert!(legacy.is_file(), "the held file is still where its owner has it");
    drop(held);
}

/// **A peer's lock makes the machine shared.** A boot may prune shared
/// app-support state only when this is false; a hardcoded true would let
/// it delete a live peer's CEF bundle.
#[test]
fn sole_instance_sees_a_peer_lock() {
    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    assert!(ws.sole_instance(), "no peer is running in a fresh fixture");

    let peer = dir.path().join("peer-config");
    std::fs::create_dir_all(&peer).expect("peer config dir");
    let base = dir.path().join("app-support");
    let held = crate::single_instance::acquire(&peer, &base)
        .expect("the peer acquires")
        .expect("the peer holds its lock");

    assert!(!ws.sole_instance(), "a peer's held lock means the machine is shared");
    drop(held);
    assert!(ws.sole_instance(), "and it is the lock, not the file, that says so");
}
