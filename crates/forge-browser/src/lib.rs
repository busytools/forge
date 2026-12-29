//! The server-owned browser: one CEF host process per org profile, and the
//! host owns that profile's tabs.
//!
//! The host is a bundle of its own (`Forge Browser.app`), staged by
//! `scripts/stage-browser-host.sh` beside forge's machine-local state, so
//! the server never links CEF into its own process and nothing here needs
//! the client installed.
//!
//! [`tools`] is the crate's own host-native tool family: the browser tool provider (the
//! Playwright tool surface) and the facade trait the workspace's host
//! implements over the fleet. It compiles on every platform, like the
//! routing half above.

// **The host that uses this is macOS's; the module still compiles for the
// lib's own tests so its routing and origin rules run on every platform.**
#[cfg(any(target_os = "macos", test))]
pub mod bridge;
#[cfg(test)]
pub(crate) mod test_support;
pub mod tools;

#[cfg(unix)]
pub mod channel;
pub mod control;
pub mod frame;
pub mod host_bundle;
pub mod idle;
pub mod input;
pub mod profiles;
pub mod tabs;

#[cfg(target_os = "macos")]
pub mod audio;
#[cfg(target_os = "macos")]
pub(crate) mod bridge_renderer;
#[cfg(target_os = "macos")]
pub(crate) mod challenge;
#[cfg(target_os = "macos")]
pub mod client_application;
#[cfg(target_os = "macos")]
pub mod custom;
#[cfg(target_os = "macos")]
pub mod dialog;
#[cfg(target_os = "macos")]
pub mod download;
#[cfg(target_os = "macos")]
pub mod driver;
#[cfg(target_os = "macos")]
pub mod engine;
#[cfg(target_os = "macos")]
pub mod host;
#[cfg(target_os = "macos")]
pub mod jsdialog;
#[cfg(target_os = "macos")]
pub mod osr;
#[cfg(target_os = "macos")]
pub mod record;
#[cfg(target_os = "macos")]
pub mod service;
#[cfg(target_os = "macos")]
pub mod spawn;
#[cfg(target_os = "macos")]
pub mod veto;
#[cfg(target_os = "macos")]
pub mod window;
