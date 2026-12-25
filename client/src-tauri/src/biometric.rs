//! The biometric proxy's client half: one gate a consumer calls with a
//! purpose, and the platform implementation behind it.
//!
//! **A consumer stores a purpose's wrapped blob, releases it through the
//! platform authenticator, or drops it.** The gate never learns what a purpose
//! means, so adding a consumer is a new purpose and its own blob shape - not a
//! new gate, a new authenticator call or a new command. `macos` and `android`
//! are the implementations; the web page's WebAuthn path sits beside them.
//!
//! The page reaches this through the commands at the bottom of the file. The
//! gate is async because the phone's Keystore and prompt answer through
//! tauri's plugin bridge; the desktop's Keychain call blocks on the system
//! dialog, so its implementation moves that work to a blocking thread.

#![allow(
    clippy::needless_pass_by_value,
    reason = "tauri's IPC macro hands every command argument by value; a reference is not a \
              CommandArg"
)]

#[cfg(target_os = "android")]
pub mod android;
#[cfg(target_os = "macos")]
pub mod macos;

use base64::Engine as _;

/// The gate's log target, kept at [`crate::DEBUG_LEVEL`]: what the platform
/// answered is per card rather than forge's health, and it is the first place
/// a gesture that could not land is visible.
pub(crate) const LOG_TARGET: &str = module_path!();

/// Whether this platform can answer at all, and with which gesture.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Availability {
    /// True when the platform authenticator can answer for this device.
    pub available: bool,
    /// True when the gesture is a biometric one; false when the fallback is
    /// the device's own password (user presence).
    pub biometric: bool,
    /// Why it cannot answer, when it cannot. The card quotes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What one release ended as, as the card draws it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Release {
    /// The platform released the blob, base64 on this boundary.
    Released { blob: String },
    /// The platform did not release it: a declined or failed gesture, a
    /// locked-out authenticator, or a store that would not answer. `reason` is
    /// the platform's own words, and the card offers the password beside it.
    Refused { reason: String },
    /// Nothing is stored for that purpose on this device, so there is nothing
    /// to release and the password is the only path.
    NotEnrolled,
}

/// One platform's authenticator, addressed by purpose.
///
/// Crate-private rather than public: the page reaches the gate through the
/// commands below, and the trait exists so every platform answers the same
/// four questions.
pub(crate) trait Gate: Send + Sync {
    /// Whether this platform can release at all, and with what gesture.
    fn availability(&self) -> impl std::future::Future<Output = Availability> + Send;
    /// Store `blob` under `purpose`, replacing any blob already there. The
    /// blob is wrapped by the consumer; this half never reads inside it.
    fn store(
        &self,
        purpose: &str,
        blob: &[u8],
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;
    /// Ask the platform authenticator for the blob behind `purpose`.
    fn release(&self, purpose: &str) -> impl std::future::Future<Output = Release> + Send;
    /// Drop the blob behind `purpose`.
    fn remove(&self, purpose: &str)
    -> impl std::future::Future<Output = Result<(), String>> + Send;
}

/// The gate this build ships.
#[cfg(target_os = "macos")]
pub(crate) type PlatformGate = macos::KeychainGate;
#[cfg(target_os = "android")]
pub(crate) type PlatformGate = android::AndroidGate;
#[cfg(not(any(target_os = "macos", target_os = "android")))]
pub(crate) type PlatformGate = Unsupported;

/// The gate this build ships, built: a unit on the desktop, the phone's
/// registered bridge handle on Android.
pub(crate) fn platform() -> PlatformGate {
    #[cfg(target_os = "macos")]
    {
        macos::KeychainGate
    }
    #[cfg(target_os = "android")]
    {
        android::AndroidGate
    }
    #[cfg(not(any(target_os = "macos", target_os = "android")))]
    {
        Unsupported
    }
}

/// A build with no platform authenticator: every call refuses with the reason,
/// which is what a desktop forge does not ship for yet.
#[cfg(not(any(target_os = "macos", target_os = "android")))]
pub(crate) struct Unsupported;

#[cfg(not(any(target_os = "macos", target_os = "android")))]
impl Gate for Unsupported {
    fn availability(&self) -> impl std::future::Future<Output = Availability> + Send {
        std::future::ready(Availability {
            available: false,
            biometric: false,
            reason: Some("this platform has no biometric gate yet".to_owned()),
        })
    }

    fn store(
        &self,
        _purpose: &str,
        _blob: &[u8],
    ) -> impl std::future::Future<Output = Result<(), String>> + Send {
        std::future::ready(Err("this platform has no biometric gate yet".to_owned()))
    }

    fn release(&self, _purpose: &str) -> impl std::future::Future<Output = Release> + Send {
        std::future::ready(Release::Refused {
            reason: "this platform has no biometric gate yet".to_owned(),
        })
    }

    fn remove(
        &self,
        _purpose: &str,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send {
        std::future::ready(Err("this platform has no biometric gate yet".to_owned()))
    }
}

/// The blob's base64, as the page and the socket both carry it, decoded for a
/// gate that wants bytes.
fn decode(blob: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(blob.as_bytes())
        .map_err(|error| format!("the wrapped blob is not base64: {error}"))
}

/// The page's door to the gate: what this device can do, and with what.
#[tauri::command]
pub async fn biometric_availability() -> Availability {
    let answer = platform().availability().await;
    log_availability(&answer);
    answer
}

/// Register one purpose's wrapped blob. **Async**, because the store may ask
/// the platform authenticator behind the scene on some platforms, and the
/// window must not wait on it.
#[tauri::command]
pub async fn biometric_store(purpose: String, blob: String) -> Result<(), String> {
    let blob = decode(&blob)?;
    platform().store(&purpose, &blob).await
}

/// Release one purpose's blob, asking the platform authenticator first.
/// **Async**, because the OS prompt blocks this call until the person answers.
#[tauri::command]
pub async fn biometric_release(purpose: String) -> Release {
    let answer = platform().release(&purpose).await;
    log_release(&purpose, &answer);
    answer
}

/// **Always on**: the card offers its gesture on this answer, so a card that
/// could not land one is answered here before it is drawn. A target kept at
/// debug, because it is per card rather than forge's health.
fn log_availability(answer: &Availability) {
    tracing::debug!(
        event_name = "biometric_availability_answered",
        available = answer.available,
        biometric = answer.biometric,
        reason = answer.reason.as_deref().unwrap_or("-"),
        "the gate answered what this device can do",
    );
}

/// **Always on, on every platform**: the one place a release's ending exists
/// whatever the gate is. Every arm stays at debug: on macOS the keychain's own
/// status line raises a refusal a person can act on to `info`, and the phone's
/// gate logs no status line, so there the answer is `debug` only - which the
/// target keeps readable.
fn log_release(purpose: &str, answer: &Release) {
    match answer {
        Release::Released { .. } => tracing::debug!(
            event_name = "biometric_release_answered",
            %purpose,
            outcome = "released",
            "the gate released the purpose's blob",
        ),
        Release::Refused { reason } => tracing::debug!(
            event_name = "biometric_release_answered",
            %purpose,
            outcome = "refused",
            %reason,
            "the gate refused the purpose's blob",
        ),
        Release::NotEnrolled => tracing::debug!(
            event_name = "biometric_release_answered",
            %purpose,
            outcome = "not_enrolled",
            "the gate holds nothing for the purpose",
        ),
    }
}

/// Drop one purpose's blob.
#[tauri::command]
pub async fn biometric_remove(purpose: String) -> Result<(), String> {
    platform().remove(&purpose).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log_bridge::through_bridge;
    use crate::log_capture;
    use tauri_plugin_log::log::Level;

    /// The lines one event produced, told apart from a parallel test's.
    fn matching<'a>(lines: &'a [log_capture::Line], event: &str) -> Vec<&'a log_capture::Line> {
        lines.iter().filter(|line| line.message.contains(event)).collect()
    }

    /// **Every ending of a release leaves one line, and the released blob is
    /// never in it.** The three variants are driven directly, because a live
    /// gesture is the one thing a test cannot raise.
    #[test]
    fn every_release_ending_leaves_a_line_without_the_blob() {
        let _held = log_capture::capture();
        let blob = "dGhlIGJ5dGVz";
        let lines = through_bridge(|| {
            log_release("vault", &Release::Released { blob: blob.to_owned() });
            log_release(
                "vault",
                &Release::Refused { reason: "the gesture was cancelled".to_owned() },
            );
            log_release("vault", &Release::NotEnrolled);
        });
        let ours = matching(&lines, "event_name=biometric_release_answered");
        assert_eq!(ours.len(), 3, "one line per ending: {lines:?}");
        assert!(
            ours.iter().all(|line| line.level == Level::Debug),
            "the command's answers are a session's own work: {lines:?}",
        );
        assert!(
            ours.iter().all(|line| line.message.contains("purpose=vault")),
            "every line says which consumer failed: {lines:?}",
        );
        for outcome in ["outcome=released", "outcome=refused", "outcome=not_enrolled"] {
            assert!(
                ours.iter().any(|line| line.message.contains(outcome)),
                "each ending is named as itself: {outcome} missing from {lines:?}",
            );
        }
        assert!(
            ours.iter().any(|line| line.message.contains("reason=the gesture was cancelled")),
            "a refusal carries the platform's words: {lines:?}",
        );
        assert!(
            !lines.iter().any(|line| line.message.contains(blob)),
            "the released blob never reaches any log line: {lines:?}",
        );
    }

    /// **The commands are the seam, not just the helpers**: a release and an
    /// availability answer each leave their line through the bridge the app
    /// installs, so deleting a call site cannot pass the suite. A purpose with
    /// nothing stored is the one release a test can drive without a gesture.
    ///
    /// **The call runs inside the scoped subscriber**, on a runtime of its
    /// own: the subscriber is thread-local, so it reaches the future polled
    /// here but not the blocking pool's worker, which is why the keychain
    /// read's line is pinned where it is written, in the macos tests. The
    /// global bridge is not installed here, because that would make the
    /// shell's own install test order-dependent.
    #[test]
    fn the_commands_leave_their_lines_through_the_shipped_bridge() {
        let _held = log_capture::capture();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime for the commands");
        let purpose = format!("wiring-test-{}", std::process::id());
        let mut answers = None;
        let lines = through_bridge(|| {
            answers = Some(runtime.block_on(async {
                let answer = biometric_release(purpose.clone()).await;
                let availability = biometric_availability().await;
                (answer, availability)
            }));
        });
        let (answer, availability) = answers.expect("the commands answered");
        let needle = format!("purpose={purpose}");
        let outcome = match answer {
            Release::Released { .. } => "released",
            Release::Refused { .. } => "refused",
            Release::NotEnrolled => "not_enrolled",
        };
        assert!(
            lines.iter().any(|line| line.message.contains(&needle)
                && line.message.contains("event_name=biometric_release_answered")
                && line.message.contains(&format!("outcome={outcome}"))),
            "the release command leaves its line and its answer: {lines:?}",
        );
        assert!(
            lines
                .iter()
                .any(|line| line.message.contains("event_name=biometric_availability_answered")
                    && line.message.contains(&format!("available={}", availability.available))),
            "the availability command leaves its answer: {lines:?}",
        );
    }

    /// **A blob that is not base64 never reaches the platform gate**: the
    /// command refuses it by name before any store call can run.
    #[tokio::test]
    async fn a_blob_that_is_not_base64_is_refused() {
        let refusal = biometric_store("vault".to_owned(), "not a wrapped blob".to_owned())
            .await
            .expect_err("a non-base64 blob is refused");
        assert!(
            refusal.starts_with("the wrapped blob is not base64: "),
            "the refusal names what failed: {refusal}",
        );
    }

    /// **The availability answer is the line a card that offered a gesture it
    /// could not land is read from**, so it carries the gate's reason and
    /// names an absent one rather than leaving the field blank.
    #[test]
    fn the_availability_answer_carries_its_reason() {
        let _held = log_capture::capture();
        let lines = through_bridge(|| {
            log_availability(&Availability {
                available: false,
                biometric: false,
                reason: Some("no sensor".to_owned()),
            });
            log_availability(&Availability { available: true, biometric: true, reason: None });
        });
        let ours = matching(&lines, "event_name=biometric_availability_answered");
        assert_eq!(ours.len(), 2, "one line per answer: {lines:?}");
        assert!(ours[0].message.contains("reason=no sensor"), "{lines:?}");
        assert!(ours[1].message.contains("reason=-"), "an absent reason is named: {lines:?}");
        assert!(
            ours.iter().all(|line| line.level == Level::Debug),
            "the answer is per card rather than forge's health: {lines:?}",
        );
    }
}
