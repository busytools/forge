//! The macOS gate: a Keychain item whose access-control policy the system
//! enforces.
//!
//! The blob is unreadable without Touch ID (or the device password when no
//! biometric is enrolled), because the item carries
//! `kSecAccessControlBiometryCurrentSet` rather than being a plain entry with
//! a prompt in front of it. The policy lives with the item: a read through any
//! other process meets the same wall, and a fingerprint set changed under the
//! item makes it unreadable, which is the OS's own invalidation.
//!
//! **A Mac whose biometry is a removable accessory carries the sensor with
//! it**: a desktop's Magic Keyboard with Touch ID takes its enrolled prints
//! along to whichever Mac it is paired to, so while it is paired elsewhere
//! the item cannot be read at all - coreauthd reports
//! `LAErrorBiometryDisconnected` and secd hands the app `-25330` (observed
//! 2026-12-14; no SDK header binds that number). The policy is still the
//! right one; the refusal is what the card has to name, and [`message`] is
//! where it is named.
//!
//! **The item is in the data protection keychain.** `kSecAttrAccessControl`
//! is supported there only, so the add and every query name
//! `kSecUseDataProtectionKeychain`.
#![allow(unsafe_code, reason = "Security and LocalAuthentication are C and Objective-C APIs")]

use std::ptr;

use base64::Engine as _;
use core_foundation::base::{CFOptionFlags, CFType, CFTypeRef, OSStatus, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::data::CFData;
use core_foundation::dictionary::{CFDictionaryRef, CFMutableDictionary};
use core_foundation::string::{CFString, CFStringRef};
use objc2_local_authentication::{LAContext, LAPolicy};
use security_framework::access_control::{ProtectionMode, SecAccessControl};
use security_framework_sys::access_control::{
    kSecAccessControlBiometryCurrentSet, kSecAccessControlUserPresence,
};
use security_framework_sys::base::{errSecAuthFailed, errSecItemNotFound, errSecSuccess};
use security_framework_sys::item::{
    kSecAttrAccessControl, kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword,
    kSecReturnAttributes, kSecReturnData, kSecUseAuthenticationUI, kSecUseAuthenticationUISkip,
    kSecUseDataProtectionKeychain, kSecValueData,
};
use security_framework_sys::keychain_item::{SecItemAdd, SecItemCopyMatching, SecItemDelete};

use super::{Availability, Gate, Release};

/// The Keychain service every forge biometric item lives under. The account
/// is the purpose, so a second consumer is a new account and nothing else.
const SERVICE: &str = "dev.vedhavyas.forge.biometric";

/// The prompt the system shows above the gesture.
const PROMPT: &str = "unlock your vault";

/// The results this module matches: the framework's own names are lower-case
/// C spellings, and a pattern wants Rust's.
const SEC_SUCCESS: OSStatus = errSecSuccess;
const SEC_ITEM_NOT_FOUND: OSStatus = errSecItemNotFound;
const SEC_AUTH_FAILED: OSStatus = errSecAuthFailed;
/// The user cancelled the system prompt.
const ERR_SEC_USER_CANCELED: OSStatus = -128;
/// The prompt could not be shown: a locked screen, or a read that asked not
/// to authenticate.
const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;
/// The process is not signed for the data protection keychain.
const ERR_SEC_MISSING_ENTITLEMENT: OSStatus = -34018;
/// The item's access control could not be satisfied: the framework asked for
/// a gesture that could not be raised.
///
/// **The number is an observation, not a bound name.** Neither the macOS SDK
/// headers nor `security-framework-sys` carries -25330, and the framework's
/// own message table answers its generic fallback for it. On 2026-12-14 secd
/// logged it for forge-client's `copy_matching` while coreauthd reported
/// `LAErrorBiometryDisconnected`, on a Mac whose only biometry was a Magic
/// Keyboard paired to another machine.
const ERR_SEC_AUTH_NEEDED: OSStatus = -25330;

// `kSecUseOperationPrompt` is a stable Security constant that
// security-framework-sys 2.17 does not bind. Declared here rather than
// framing the system's default prompt, which names the item and not the act.
unsafe extern "C" {
    static kSecUseOperationPrompt: CFStringRef;
}

/// A framework constant as a wrapped string. Every caller passes one of
/// Security.framework's own statics, which are immortal and read-only; the
/// read is unsafe only because an extern static is not type-checked by the
/// compiler.
macro_rules! constant {
    ($name:ident) => {{
        // SAFETY: `$name` is one of Security.framework's own constants.
        unsafe { wrap_constant($name) }
    }};
}

/// The macOS gate: one Keychain item per purpose, under one service.
pub struct KeychainGate;

impl Gate for KeychainGate {
    async fn availability(&self) -> Availability {
        // **The probe is a synchronous keychain add and delete**, so it runs
        // on the blocking pool with the rest of the gate's work rather than
        // on an async worker.
        match tokio::task::spawn_blocking(Self::availability_now).await {
            Ok(availability) => availability,
            Err(_) => Availability {
                available: false,
                biometric: false,
                reason: Some("the keychain check did not run".to_owned()),
            },
        }
    }

    async fn store(&self, purpose: &str, blob: &[u8]) -> Result<(), String> {
        let purpose = purpose.to_owned();
        let blob = blob.to_vec();
        match tokio::task::spawn_blocking(move || Self::store_now(&purpose, &blob)).await {
            Ok(result) => result,
            Err(error) => Err(format!("the keychain task did not run: {error}")),
        }
    }

    async fn release(&self, purpose: &str) -> Release {
        let purpose = purpose.to_owned();
        // The prompt blocks this thread until the person answers, which is
        // exactly why it runs on the blocking pool.
        match tokio::task::spawn_blocking(move || Self::read(&purpose, false)).await {
            Ok(release) => release,
            Err(error) => {
                Release::Refused { reason: format!("the keychain task did not run: {error}") }
            }
        }
    }

    async fn remove(&self, purpose: &str) -> Result<(), String> {
        let purpose = purpose.to_owned();
        match tokio::task::spawn_blocking(move || Self::remove_now(&purpose)).await {
            Ok(result) => result,
            Err(error) => Err(format!("the keychain task did not run: {error}")),
        }
    }
}

impl KeychainGate {
    fn availability_now() -> Availability {
        // **A data protection item with an access control needs a signed app
        // with an application identifier**, so an ad-hoc build or one run
        // from a checkout cannot enrol even though the sensor is there. The
        // probe asks the same question `store` asks, and a failure is drawn
        // as the reason rather than promising a gesture that cannot land.
        static PROBE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let purpose = format!(
            "availability-{}-{}",
            std::process::id(),
            PROBE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        // **A crashed probe's item can collide after a restart**: the purpose
        // carries the pid and a counter, and both can repeat, so the probe
        // clears the purpose before it writes its own.
        let _ = Self::remove_now(&purpose);
        let refusal = match Self::add_now(&purpose, b"x") {
            Ok(SEC_SUCCESS) => None,
            Ok(other) => Some(message(other)),
            Err(error) => Some(error),
        };
        let _ = Self::remove_now(&purpose);
        if let Some(reason) = refusal {
            return Availability { available: false, biometric: false, reason: Some(reason) };
        }
        // Biometry usable now: enrolled, unlocked, not locked out. A Mac with
        // no Touch ID still answers, through the device password, which the
        // card draws as the non-biometric fallback.
        Availability { available: true, biometric: biometric_available(), reason: None }
    }

    fn store_now(purpose: &str, blob: &[u8]) -> Result<(), String> {
        // **Delete before add.** The policy is fixed when the item is created,
        // so replacing a blob is a new item; a duplicate would keep the old
        // bytes and the old policy.
        Self::remove_now(purpose)?;
        match Self::add_now(purpose, blob)? {
            SEC_SUCCESS => Ok(()),
            other => Err(message(other)),
        }
    }

    /// The item's add, answering the framework's status. Split out so the
    /// tests' reachability probe asks exactly the question the store asks:
    /// a probe that wrote a plainer item would pass where this one is refused.
    fn add_now(purpose: &str, blob: &[u8]) -> Result<OSStatus, String> {
        // `biometric_available`, not `availability_now`: the latter probes by
        // calling this add, and asking it here would recurse.
        let flags = access_flags(biometric_available());
        let control = SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
            flags,
        )
        .map_err(|error| format!("the access-control policy could not be built: {error}"))?;

        let mut attributes = base_attributes(purpose);
        attributes.add(&constant!(kSecValueData), &CFData::from_buffer(blob).as_CFType());
        attributes.add(&constant!(kSecAttrAccessControl), &control.as_CFType());
        // SAFETY: `attributes` is a live dictionary for the duration of the
        // call and the result reference is not asked for.
        Ok(unsafe { SecItemAdd(dictionary_ref(&attributes), ptr::null_mut()) })
    }

    fn remove_now(purpose: &str) -> Result<(), String> {
        let query = base_query(purpose);
        // SAFETY: `query` is a live dictionary of the framework's own key
        // types for the duration of the call.
        let status = unsafe { SecItemDelete(dictionary_ref(&query)) };
        match status {
            SEC_SUCCESS | SEC_ITEM_NOT_FOUND => Ok(()),
            other => Err(message(other)),
        }
    }

    /// The release read: the gesture prompt, unless `skip` makes it refuse
    /// instead.
    fn read(purpose: &str, skip: bool) -> Release {
        // **Data only**: asking for the attributes as well would make the
        // framework answer a dictionary, which the success arm below wraps as
        // CFData. The query is the item's own attributes plus the data.
        let mut query = base_attributes(purpose);
        query.add(&constant!(kSecReturnData), &CFBoolean::true_value().as_CFType());
        if skip {
            query.add(
                &constant!(kSecUseAuthenticationUI),
                &constant!(kSecUseAuthenticationUISkip).as_CFType(),
            );
        } else {
            query.add(&constant!(kSecUseOperationPrompt), &CFString::new(PROMPT).as_CFType());
        }
        let mut out: CFTypeRef = ptr::null();
        // SAFETY: `query` is a live dictionary for the duration of the call,
        // and `out` is a valid place for the framework to write the item's
        // data.
        let status = unsafe { SecItemCopyMatching(dictionary_ref(&query), &raw mut out) };
        let release = match status {
            SEC_SUCCESS => {
                // SAFETY: a successful read returns a create-rule CFData,
                // which wrapping and dropping releases exactly once.
                let data = unsafe { CFData::wrap_under_create_rule(out.cast()) };
                Release::Released {
                    blob: base64::engine::general_purpose::STANDARD.encode(data.bytes()),
                }
            }
            SEC_ITEM_NOT_FOUND => Release::NotEnrolled,
            other => Release::Refused { reason: message(other) },
        };
        log_read(purpose, skip, status, &release);
        release
    }
}

/// One line per read, at the level its ending earns.
///
/// **Always on**: the framework's status is the only place the platform's own
/// answer exists, and it is what names a refusal the card draws. A gesture
/// the person cancelled or a prompt the system could not raise is their own
/// attempt and stays debug; a refusal they can act on is information.
///
/// **A failed match stays information**, though it is the person's own
/// attempt: the same number is the framework's generic authorization failure,
/// and an item invalidated by a changed fingerprint set may answer it - which
/// the person fixes by enrolling again, not by retrying. The gate cannot tell
/// the two apart, so the level takes the safer side.
///
/// The target is kept at debug either way, so nothing here is silenced by the
/// demotion. `skip` is recorded because a skipped read hides an existing item
/// and answers not-found, which is otherwise indistinguishable from a
/// genuinely absent one.
fn log_read(purpose: &str, skip: bool, status: OSStatus, release: &Release) {
    match release {
        Release::Refused { reason } => {
            let actionable =
                status != ERR_SEC_USER_CANCELED && status != ERR_SEC_INTERACTION_NOT_ALLOWED;
            if actionable {
                tracing::info!(
                    event_name = "biometric_gate_read",
                    purpose,
                    skip,
                    %status,
                    %reason,
                    "the keychain refused the purpose's blob",
                );
            } else {
                tracing::debug!(
                    event_name = "biometric_gate_read",
                    purpose,
                    skip,
                    %status,
                    %reason,
                    "the keychain's gesture did not complete",
                );
            }
        }
        Release::Released { .. } | Release::NotEnrolled => tracing::debug!(
            event_name = "biometric_gate_read",
            purpose,
            skip,
            %status,
            "the keychain answered the purpose's read",
        ),
    }
}

/// The access-control flags a write uses: the biometric-only set where the
/// sensor is there, user presence (the device password) where it is not,
/// rather than an item nothing on that Mac can read.
fn access_flags(biometric: bool) -> CFOptionFlags {
    if biometric { kSecAccessControlBiometryCurrentSet } else { kSecAccessControlUserPresence }
}

fn account(purpose: &str) -> CFString {
    CFString::new(&format!("purpose-{purpose}"))
}

/// The framework owns the constant for the process's life, so the get rule's
/// retain never frees one.
fn wrap_constant(reference: CFStringRef) -> CFString {
    // SAFETY: the caller's macro passes a `kSec...` constant, which is
    // immortal.
    unsafe { CFString::wrap_under_get_rule(reference) }
}

/// The attributes every item of this service carries.
fn base_attributes(purpose: &str) -> CFMutableDictionary<CFString, CFType> {
    let mut attributes = CFMutableDictionary::new();
    attributes.add(&constant!(kSecClass), &constant!(kSecClassGenericPassword).as_CFType());
    attributes.add(&constant!(kSecAttrService), &CFString::new(SERVICE).as_CFType());
    attributes.add(&constant!(kSecAttrAccount), &account(purpose).as_CFType());
    attributes.add(&constant!(kSecUseDataProtectionKeychain), &CFBoolean::true_value().as_CFType());
    attributes
}

/// The matching query for one purpose: the attributes, never the data.
fn base_query(purpose: &str) -> CFMutableDictionary<CFString, CFType> {
    let mut query = base_attributes(purpose);
    query.add(&constant!(kSecReturnAttributes), &CFBoolean::true_value().as_CFType());
    query
}

fn dictionary_ref(dictionary: &CFMutableDictionary<CFString, CFType>) -> CFDictionaryRef {
    // A `CFMutableDictionary` is a `CFDictionary`; the cast only drops the
    // mutability the C calls do not take.
    dictionary.as_concrete_TypeRef().cast()
}

/// Whether a biometric gesture can be evaluated right now. The unsafe call is
/// wrapped once, so the gate's own body stays a question.
fn biometric_available() -> bool {
    // SAFETY: a fresh context evaluates a policy constant; the error output is
    // not used.
    unsafe {
        let context = LAContext::new();
        context.canEvaluatePolicy_error(LAPolicy::DeviceOwnerAuthenticationWithBiometrics)
    }
    .is_ok()
}

/// The platform's own words for a failed call.
fn message(status: OSStatus) -> String {
    match status {
        ERR_SEC_USER_CANCELED => "the gesture was cancelled".to_owned(),
        ERR_SEC_INTERACTION_NOT_ALLOWED => {
            "the authenticator could not ask for the gesture".to_owned()
        }
        ERR_SEC_MISSING_ENTITLEMENT => {
            "the app is not signed for the keychain it stores the blob in".to_owned()
        }
        ERR_SEC_AUTH_NEEDED => {
            "the keychain could not satisfy this item's Touch ID requirement; if this Mac's Touch \
             ID is on a separate keyboard, check it is paired to this Mac"
                .to_owned()
        }
        SEC_AUTH_FAILED => "the authenticator refused the gesture".to_owned(),
        other => format!("the keychain answered {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A live item on this machine, under a purpose no real consumer uses.
    ///
    /// **Presence itself is only observable through the gesture the item's
    /// policy demands**, and an automated run has none: a skipped read of the
    /// protected item hides it and answers not-enrolled (measured against a
    /// Developer ID-signed probe on 2026-11-27). What this test can pin is the
    /// policy itself and that every write lands - storing, replacing and
    /// removing all succeed, and a replacement would answer a duplicate item
    /// if the delete-then-add had not run.
    ///
    /// **A runner outside the graphical login skips with the platform's
    /// reason** rather than failing: a process launched from the system
    /// launchd domain cannot open the login keychain at all, so the failure
    /// would be the session's and not the gate's. Any other status is the
    /// gate's and fails below.
    #[tokio::test]
    async fn the_item_is_written_under_a_policy_that_wants_a_gesture() {
        if let Some(reason) = keychain_unreachable() {
            eprintln!("skipped: {reason}");
            return;
        }
        let purpose = format!("test-{}", std::process::id());

        KeychainGate::store_now(&purpose, b"wrapped secret for the gate test")
            .expect("the item is stored");
        assert_eq!(
            KeychainGate::read(&purpose, true),
            Release::NotEnrolled,
            "a read that refuses to authenticate cannot see the blob",
        );

        // A second store replaces the bytes rather than duplicating the item.
        KeychainGate::store_now(&purpose, b"second").expect("the item is replaced");

        KeychainGate::remove_now(&purpose).expect("the item is removed");
        KeychainGate::remove_now(&purpose)
            .expect("removing a purpose with nothing stored is not a failure");
    }

    /// A second consumer is a second purpose on the same gate: no new item
    /// class and no new code path, and each purpose owns its own account.
    ///
    /// As above, presence is not observable without the gesture, so this does
    /// not claim it; the account the write uses is what pins the isolation.
    #[tokio::test]
    async fn a_second_consumer_is_only_a_purpose() {
        if let Some(reason) = keychain_unreachable() {
            eprintln!("skipped: {reason}");
            return;
        }
        let first = format!("test-first-{}", std::process::id());
        let second = format!("test-second-{}", std::process::id());

        let status =
            KeychainGate::add_now(&first, b"first consumer's shape").expect("the first is written");
        assert_eq!(status, SEC_SUCCESS, "the first is added: {}", message(status));
        let status = KeychainGate::add_now(&second, b"second").expect("the second is written");
        assert_eq!(status, SEC_SUCCESS, "the second is added: {}", message(status));
        assert_eq!(
            account(&second).to_string(),
            format!("purpose-{second}"),
            "each purpose owns its account",
        );

        KeychainGate::remove_now(&first).expect("the first is removed");
        KeychainGate::remove_now(&second).expect("the second is removed");
    }

    /// Whether this process's session can reach a keychain at all, and why not
    /// when it cannot.
    ///
    /// **The probe asks the gate's own question**: an access-controlled data
    /// protection item, the shape `store` creates, under a purpose unique to
    /// the process so parallel test processes cannot race on one account. A
    /// plain login-keychain item answers a narrower question and succeeds on
    /// a runner whose binary is unsigned, which is how CI once failed here
    /// after the probe said the keychain was reachable.
    fn keychain_unreachable() -> Option<String> {
        let purpose = format!("self-check-{}", std::process::id());
        let status = KeychainGate::add_now(&purpose, b"x").ok();
        // Delete whatever the probe wrote, whatever it answered.
        let _ = KeychainGate::remove_now(&purpose);
        harness_refusal(status?)
    }

    /// Why the probe's status means this harness cannot exercise the live
    /// item, or `None` when it can.
    ///
    /// **-34018 is the harness's refusal, not the gate's**: an
    /// access-controlled item needs a signed app with an application
    /// identifier, so CI's ad-hoc binary and an uninstalled debug build are
    /// refused while a plain login-keychain item still succeeds. The live
    /// path waits on the Developer ID-signed app, row afcdebf4.
    fn harness_refusal(status: OSStatus) -> Option<String> {
        const ERR_SEC_WR_PERM: OSStatus = -61;
        const ERR_SEC_NOT_AVAILABLE: OSStatus = -25291;
        match status {
            ERR_SEC_WR_PERM | ERR_SEC_NOT_AVAILABLE => Some(
                "this process's session cannot open the login keychain (run the shell's tests \
                 from a graphical login, or the installed app)"
                    .to_owned(),
            ),
            ERR_SEC_MISSING_ENTITLEMENT => Some(
                "this build is not signed for the data protection keychain, so the live \
                 keychain item cannot be created here (the Developer ID-signed app is row \
                 afcdebf4)"
                    .to_owned(),
            ),
            _ => None,
        }
    }

    /// The read's success arm, on an item that needs no gesture: a plain data
    /// protection item carries no access control, so the gate's own query
    /// returns its bytes and the CFData wrap is exercised wherever the
    /// machine can make one.
    #[test]
    fn a_plain_item_reads_back_as_its_bytes() {
        if let Some(reason) = keychain_unreachable() {
            eprintln!("skipped: {reason}");
            return;
        }
        let purpose = format!("plain-{}", std::process::id());
        let mut attributes = base_attributes(&purpose);
        attributes.add(&constant!(kSecValueData), &CFData::from_buffer(b"the bytes").as_CFType());
        // SAFETY: `attributes` is a live dictionary for the duration of the
        // call and no result reference is asked for.
        let status = unsafe { SecItemAdd(dictionary_ref(&attributes), ptr::null_mut()) };
        assert_eq!(status, SEC_SUCCESS, "the plain item is added: {}", message(status));
        assert_eq!(
            KeychainGate::read(&purpose, true),
            Release::Released { blob: "dGhlIGJ5dGVz".to_owned() },
            "the gate reads the item's bytes out of the CFData",
        );
        let _ = KeychainGate::remove_now(&purpose);
    }

    /// The policy choice is pinned: a sensor present gets the biometric-only
    /// set, and a Mac without one falls back to user presence rather than an
    /// item nothing can read.
    #[test]
    fn the_access_control_follows_the_sensor() {
        assert_eq!(access_flags(true), kSecAccessControlBiometryCurrentSet);
        assert_ne!(access_flags(true), kSecAccessControlUserPresence);
        assert_eq!(access_flags(false), kSecAccessControlUserPresence);
    }

    /// **The refusal a removable accessory produces is named.** A Mac whose
    /// biometry is a keyboard's Touch ID answers -25330 while that keyboard is
    /// paired to another machine (observed 2026-12-14: secd's ACL evaluation
    /// met `LAErrorBiometryDisconnected`, and the card drew a bare number).
    /// The words name the accessory and where to check it.
    #[test]
    fn the_removable_accessory_refusal_is_named() {
        let reason = message(ERR_SEC_AUTH_NEEDED);
        assert!(reason.contains("separate keyboard"), "the accessory is named: {reason}");
        assert!(reason.contains("paired to this Mac"), "and where to check it: {reason}");
        assert!(!reason.contains("-25330"), "the card does not draw a bare status: {reason}");
    }

    /// **The shared status map names no password path.** It serves every
    /// purpose, so a consumer's remedy would be drawn for the wrong one; the
    /// card draws its own link. Every arm is checked, not just the one this
    /// cut added.
    #[test]
    fn the_status_map_names_no_password_path() {
        let named = [
            ERR_SEC_USER_CANCELED,
            ERR_SEC_INTERACTION_NOT_ALLOWED,
            ERR_SEC_MISSING_ENTITLEMENT,
            ERR_SEC_AUTH_NEEDED,
            SEC_AUTH_FAILED,
            SEC_ITEM_NOT_FOUND,
            SEC_SUCCESS,
            -12345,
        ];
        for status in named {
            let reason = message(status);
            assert!(
                !reason.to_lowercase().contains("password"),
                "a status the map names reaches every purpose: {status} says {reason}",
            );
        }
    }

    /// **A read's ending leaves its status, and a released blob is never in
    /// the line.** The status is the one thing the platform says that the
    /// card's words paraphrase, so it is what the next incident is read from;
    /// and the skip flag is what tells a hidden item from an absent one.
    #[test]
    fn a_read_ending_leaves_its_status_without_the_blob() {
        use tauri_plugin_log::log::Level;

        let _held = crate::log_capture::capture();
        // **A purpose of its own**: the live-keychain tests call `read` too,
        // and the capture buffer is the whole process's.
        let purpose = format!("log-test-{}", std::process::id());
        let blob = "dGhlIGJ5dGVz";
        let lines = crate::log_bridge::through_bridge(|| {
            log_read(&purpose, false, SEC_SUCCESS, &Release::Released { blob: blob.to_owned() });
            log_read(
                &purpose,
                false,
                ERR_SEC_AUTH_NEEDED,
                &Release::Refused { reason: message(ERR_SEC_AUTH_NEEDED) },
            );
            for theirs in [ERR_SEC_USER_CANCELED, ERR_SEC_INTERACTION_NOT_ALLOWED, SEC_AUTH_FAILED]
            {
                log_read(&purpose, false, theirs, &Release::Refused { reason: message(theirs) });
            }
            log_read(&purpose, true, SEC_ITEM_NOT_FOUND, &Release::NotEnrolled);
        });
        let ours: Vec<_> = lines
            .iter()
            .filter(|line| line.message.contains(&format!("purpose={purpose}")))
            .collect();
        assert_eq!(ours.len(), 6, "one line per read: {lines:?}");
        assert!(
            ours.iter().any(|line| line.level == Level::Info
                && line.message.contains(&format!("status={ERR_SEC_AUTH_NEEDED}"))),
            "a refusal the person can act on is information: {lines:?}",
        );
        for theirs in [ERR_SEC_USER_CANCELED, ERR_SEC_INTERACTION_NOT_ALLOWED] {
            assert!(
                ours.iter().any(|line| line.level == Level::Debug
                    && line.message.contains(&format!("status={theirs}"))),
                "the person's own attempt stays debug: {lines:?}",
            );
        }
        assert!(
            ours.iter().any(|line| line.level == Level::Info
                && line.message.contains(&format!("status={SEC_AUTH_FAILED}"))),
            "a failed match stays information: it may be an item that must be re-enrolled: {lines:?}",
        );
        assert!(
            ours.iter().any(|line| line.message.contains("skip=true")
                && line.message.contains(&format!("status={SEC_ITEM_NOT_FOUND}"))),
            "a skipped read is told apart from an absent item: {lines:?}",
        );
        assert!(
            !ours.iter().any(|line| line.message.contains(blob)),
            "the released blob never reaches a log line: {lines:?}",
        );
    }

    /// **`read` is the seam, not just the helper**: the status it logs is the
    /// one the framework returned, so a read that logged a fixed status
    /// cannot pass. A purpose with nothing stored answers not-found without a
    /// gesture, which is what makes this drivable.
    #[test]
    fn a_read_leaves_the_status_the_framework_returned() {
        let _held = crate::log_capture::capture();
        let purpose = format!("read-wiring-{}", std::process::id());
        let mut answer = None;
        let lines = crate::log_bridge::through_bridge(|| {
            answer = Some(KeychainGate::read(&purpose, false));
        });
        let answer = answer.expect("the read answered");
        let needle = format!("purpose={purpose}");
        let ours: Vec<_> = lines.iter().filter(|line| line.message.contains(&needle)).collect();
        assert_eq!(ours.len(), 1, "the read leaves one line: {lines:?}");
        assert!(
            ours[0].message.contains("event_name=biometric_gate_read"),
            "the line is the read's own: {lines:?}",
        );
        match answer {
            Release::NotEnrolled => assert!(
                ours[0].message.contains(&format!("status={SEC_ITEM_NOT_FOUND}")),
                "a not-found read logs the framework's own number: {lines:?}",
            ),
            Release::Refused { .. } => {
                // **The number is the one that refused it**: a call site
                // passing a fixed status would log success or not-found, and
                // neither can be what a refusal answers.
                assert!(
                    !ours[0].message.contains(&format!("status={SEC_SUCCESS}")),
                    "a refusal does not log success: {lines:?}"
                );
                assert!(
                    !ours[0].message.contains(&format!("status={SEC_ITEM_NOT_FOUND}")),
                    "a refusal is not a missing item: {lines:?}"
                );
                assert!(
                    ours[0].message.contains("status="),
                    "and the number is on the line: {lines:?}"
                );
            }
            Release::Released { .. } => panic!("a purpose with nothing stored cannot release"),
        }
    }

    /// The classifier the probe relies on: the named refusals skip with their
    /// reasons, and an unknown status is the gate's, not the harness's, so it
    /// goes down to the real call rather than passing as a skip.
    #[test]
    fn the_harness_refusal_names_only_the_conditions_it_knows() {
        assert!(harness_refusal(SEC_SUCCESS).is_none());
        assert!(
            harness_refusal(ERR_SEC_MISSING_ENTITLEMENT)
                .is_some_and(|reason| reason.contains("afcdebf4")),
            "an unsigned build is the harness's own refusal"
        );
        assert!(harness_refusal(-61).is_some(), "errSecWrPerm");
        assert!(harness_refusal(-25291).is_some(), "errSecNotAvailable");
        assert!(harness_refusal(-12345).is_none(), "an unknown status is the gate's");
    }

    /// Availability answers what the platform can do now: an LAContext is
    /// constructible and its policy evaluates one way or the other.
    #[tokio::test]
    async fn availability_answers_without_prompting() {
        let availability = KeychainGate.availability().await;
        // **Availability asks the same question the store asks**, so a
        // harness that cannot create the item says so here too rather than
        // promising a gesture that cannot land.
        if keychain_unreachable().is_some() {
            assert!(!availability.available, "an unreachable gate is unavailable");
            assert!(availability.reason.is_some(), "and names the platform's reason");
        } else {
            assert!(availability.available, "the gate is usable on this machine");
            assert!(availability.reason.is_none());
        }
    }
}
