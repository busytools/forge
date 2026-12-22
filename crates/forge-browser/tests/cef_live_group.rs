//! The `cef-live` group's filter has to name every test binary that boots a
//! host: two CEF hosts at once starve the macOS runner, so an ungrouped
//! binary runs beside a grouped one and recreates exactly that.
//! `dialog_live` booted a host and was missing from the list, failing the
//! same test on repeated CI runs before the omission was found, so the list
//! is checked against both crates' test directories rather than trusted.
//!
//! The check is textual: it looks for the call sites each crate's live tests
//! boot through. A boot hidden behind an alias or a helper in another module
//! evades it, which is why the needles are named here rather than guessed.

use std::path::PathBuf;

/// forge-browser's live tests boot a host directly, or through the shared
/// `support::Live` start helper (whose `start` and `start_with_inner` share one
/// implementation). Built from parts so this file does not match its own
/// needles when the scan reads the directory it lives in.
const BROWSER_BOOT: &str = concat!("Host", "::", "start");
const BROWSER_BOOT_HELPER: &str = concat!("Live::", "start");

/// forge-server's live tests boot through the browser service instead.
const SERVER_BOOTS: [&str; 3] = ["BrowserService", "spawn_with", "checked_executable"];

/// The comment above the `cef-live` group states the rule; this is what
/// makes a binary that skips it fail here instead of on a CI runner.
#[test]
fn host_booting_test_binaries_join_the_cef_live_group() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = std::fs::read_to_string(manifest.join("../../.config/nextest.toml"))
        .expect("read the nextest config");
    let filter = config
        .split("[[profile.default.overrides]]")
        .find(|block| block.contains("test-group = 'cef-live'"))
        .expect("the cef-live override is present");
    // A binary in the group still boots beside an ungrouped one if the group
    // stopped serialising, so the property the membership serves is checked
    // too. Moving the override elsewhere is beyond what a text check sees.
    assert!(config.contains("max-threads = 1"), "the cef-live group must still serialise hosts");

    for (dir, needles, sentinel) in [
        (
            "../../crates/forge-browser/tests",
            &[BROWSER_BOOT, BROWSER_BOOT_HELPER][..],
            "dialog_live",
        ),
        ("../../crates/forge-server/tests", &SERVER_BOOTS[..], "browser_service"),
    ] {
        let directory = manifest.join(dir);
        let mut files: Vec<PathBuf> = std::fs::read_dir(&directory)
            .expect("read a test directory")
            .map(|entry| entry.expect("directory entry").path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("rs"))
            .collect();
        files.sort();

        let mut booters = Vec::new();
        for path in &files {
            let source = std::fs::read_to_string(path).expect("read a test file");
            if !needles.iter().any(|needle| source.contains(needle)) {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .expect("a test file's stem is its binary name");
            assert!(
                filter.contains(&format!("binary({name})")),
                "{name} boots a host and must join the cef-live group in \
                 .config/nextest.toml: an ungrouped host runs beside a grouped one, \
                 and two hosts at once starve the macOS runner"
            );
            booters.push(name.to_owned());
        }

        // A sentinel per directory, so a scan that found nothing (a moved
        // directory, a renamed needle) fails here instead of passing vacuously.
        assert!(
            booters.iter().any(|name| name == sentinel),
            "the scan of {dir} must find the host-booting binaries; it found {booters:?}"
        );
    }
}

/// **The local exclusion is a second copy of this list, and drift is silent.**
/// `test-all` skips the host-booting binaries with its own `-E` filter, so two
/// local runs can go at once without booting hosts into each other (the
/// machine-wide lock is gone). A binary that joins the nextest group but not
/// the justfile's filter boots locally beside another run, which is the exact
/// collision the exclusion exists to prevent; comparing the two lists here
/// makes that drift fail a test rather than a gate.
#[test]
fn the_local_test_all_exclusion_matches_the_cef_live_group() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = std::fs::read_to_string(manifest.join("../../.config/nextest.toml"))
        .expect("read the nextest config");
    let group = config
        .split("[[profile.default.overrides]]")
        .find(|block| block.contains("test-group = 'cef-live'"))
        .expect("the cef-live override is present");
    let justfile =
        std::fs::read_to_string(manifest.join("../../justfile")).expect("read the justfile");
    let recipe = justfile.split("\ntest-all:").nth(1).expect("the test-all recipe is present");
    // A recipe's body is the indented lines after its header; the next line at
    // column zero ends it.
    let body: String = recipe
        .lines()
        .take_while(|line| line.trim().is_empty() || line.starts_with(char::is_whitespace))
        .collect::<Vec<_>>()
        .join("\n");

    let binaries = |text: &str| -> Vec<String> {
        let mut names = Vec::new();
        let mut rest = text;
        while let Some(at) = rest.find("binary(") {
            rest = &rest[at + "binary(".len()..];
            let Some(end) = rest.find(')') else { break };
            names.push(rest[..end].to_owned());
            rest = &rest[end..];
        }
        names.sort();
        names
    };

    let grouped = binaries(group);
    let excluded = binaries(&body);
    assert!(
        !excluded.is_empty(),
        "test-all must carry the -E exclusion; the scan found none in its body: {body}"
    );
    assert_eq!(
        excluded, grouped,
        "test-all's local exclusion and the cef-live group must name the same \
         binaries: one in a list but not the other either boots a host locally \
         beside another run, or never runs in the group it needs"
    );
}
