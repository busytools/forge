//! The file module's root re-exports, read from outside the crate.
//!
//! A descendant test inside the crate still compiles if either re-export
//! narrows to `pub(crate)`, so these import the names through
//! `forge_tools::native::file` the way a host crate does.

use forge_tools::native::file::IMAGE_EXTENSIONS;
#[cfg(not(windows))]
use forge_tools::native::file::glob_search_dir;

#[test]
fn the_root_export_keeps_the_image_extensions() {
    assert!(IMAGE_EXTENSIONS.contains(&".png"));
    assert!(IMAGE_EXTENSIONS.contains(&".webp"));
}

// Unix expectations: on Windows the backslash is a separator and a bare
// `/...` pattern is not absolute, so the test would fail rather than skip.
#[cfg(not(windows))]
#[test]
fn the_root_export_keeps_the_glob_search_dir_spelling() {
    // The connector's gate root display reads the static directory through
    // the root export and keeps the pattern's own spelling, trailing
    // separator included.
    assert_eq!(glob_search_dir("/tmp/dir//*.txt"), Some("/tmp/dir/".to_owned()));
    // Node's `path.sep`: Unix splits on `/` alone, so a backslash stays in
    // the base name; Windows matches the backslash too.
    assert_eq!(glob_search_dir("/tmp/x\\y*"), Some("/tmp".to_owned()));
}
