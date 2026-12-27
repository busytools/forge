//! `biometric_enrolments()`: the device enrolments the home read carries and
//! the vault page draws.

use forge_primitives::biometric::BiometricEnrolment;

use super::ViewSurface;

impl ViewSurface {
    /// Every device's enrolment, with no wrapped blob in it: the list carries
    /// which purposes a device enrolled and when each was last released, and
    /// the bytes stay behind a release.
    ///
    /// A store that cannot be read is an error rather than an empty list, so
    /// a reader can tell "no device is enrolled" from "the list could not be
    /// read".
    pub fn biometric_enrolments(&self) -> Result<Vec<BiometricEnrolment>, String> {
        self.workspace.biometric_enrolments()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use forge_primitives::biometric::BiometricBlob;
    use forge_workspace::Command;

    use super::*;

    /// The two commands a client drives answer with what a view reads: an
    /// enrol lands in the list, and a release hands back the same bytes.
    #[test]
    fn an_enrolment_is_what_the_view_reads_and_what_a_release_answers() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let config = forge_tools::vault::VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(
            forge_tools::vault::session::test_session(&config, None, "test").expect("a session"),
        );
        forge_tools::vault::session::test_install_unlocked(
            &session,
            forge_tools::vault::crypto::Unlocked {
                user_key: forge_tools::vault::crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        workspace.test_install_vault_session(session);
        workspace.test_grant_vault_enrolment(7);
        let id = uuid::Uuid::new_v4();
        let blob = BiometricBlob::encode(b"wrapped-secret");

        workspace
            .dispatch(Command::BiometricEnrol {
                enrolment: id,
                device: "Alex's MacBook Pro".to_owned(),
                purpose: "vault".to_owned(),
                blob: blob.blob.clone(),
                respond: None,
                initiator: Some(7),
            })
            .expect("the enrol routes");

        let view = ViewSurface::new(Arc::clone(&workspace)).biometric_enrolments().expect("read");
        assert_eq!(view.len(), 1);
        assert_eq!(view[0].id, id);
        assert_eq!(view[0].device, "Alex's MacBook Pro");
        assert_eq!(view[0].purposes[0].purpose, "vault");
        assert!(
            serde_json::to_value(&view[0]).expect("renders").get("blob").is_none(),
            "the list a view reads carries no wrapped blob",
        );

        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(Command::BiometricRelease {
                enrolment: id,
                purpose: "vault".to_owned(),
                respond: Some(sender),
                initiator: None,
            })
            .expect("the release routes");
        let answer = receiver.try_recv().expect("answered").expect("the purpose is enrolled");
        assert_eq!(answer, blob);
    }

    /// A release naming a purpose the device never enrolled answers `null`,
    /// which is the state a client falls back to the password on.
    #[test]
    fn a_release_for_an_unenrolled_purpose_answers_nothing() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let (sender, mut receiver) = tokio::sync::oneshot::channel();

        workspace
            .dispatch(Command::BiometricRelease {
                enrolment: uuid::Uuid::new_v4(),
                purpose: "vault".to_owned(),
                respond: Some(sender),
                initiator: None,
            })
            .expect("the release routes");

        assert_eq!(receiver.try_recv().expect("answered"), None);
    }
}
