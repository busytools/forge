use super::*;
use crate::config::LoadedProject;

fn project_with_mode(
    permission_mode: forge_primitives::permission::PermissionMode,
) -> LoadedProject {
    LoadedProject {
        name: "forge".to_owned(),
        path: PathBuf::from("/tmp/forge"),
        project_key: forge_userdata::catalog::scan::project_key_for_directory(Some("/tmp/forge")),
        connector: None,
        display_path: "~/Projects/forge".to_owned(),
        org: "Personal".to_owned(),
        accounts: vec!["Stargate".to_owned()],
        fallback_accounts: Vec::new(),
        model: None,
        env: HashMap::new(),
        env_file: None,
        max_threads: None,
        permission_mode,
        document_roots: Vec::new(),
        handoff: None,
        browser_profile: forge_primitives::browser::ProfileKey::of("Personal", "default")
            .expect("a profile key"),
        slack_workspace: None,
        engine: forge_agent::client::EngineSetting::built_in(),
    }
}

fn stamped_mode(settings: &SessionLaunchSettings) -> Option<String> {
    settings
        .settings
        .as_ref()
        .and_then(|s| s.get("permissions"))
        .and_then(|p| p.get("defaultMode"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

#[test]
fn project_mode_stamps_fresh_spawn_settings_and_projectless_leaves_them() {
    let bypass = project_with_mode(forge_primitives::permission::PermissionMode::BypassPermissions);
    let mut stamped = SessionLaunchSettings::default();
    apply_project_permission_mode(Some(&bypass), &mut stamped);
    assert_eq!(
        stamped_mode(&stamped).as_deref(),
        Some("bypassPermissions"),
        "a project carrying permission_mode stamps the fresh spawn settings",
    );

    let mut untouched = SessionLaunchSettings::default();
    apply_project_permission_mode(None, &mut untouched);
    assert!(
        untouched.settings.is_none(),
        "a spawn that resolved to no project leaves fresh settings untouched"
    );
}
