//! `vault_state()`, `vault_enrolment_claim()`, `vault_claim_holds()` and
//! `forget_vault_connection()`: the shared vault session's lock state and
//! idle bound, a claimed enrolment's refresh token, whether its vault purpose
//! row survives, and the per-connection enrolment state a close drops.

use super::ViewSurface;

impl ViewSurface {
    /// The shared vault session's state, or `None` when no `[vault]` is
    /// configured.
    pub fn vault_state(&self) -> Option<forge_workspace::VaultState> {
        self.workspace.vault_state()
    }

    /// **An enrolment claim**: `Some` whenever this device's purpose row
    /// exists, carrying the refresh token the session holds now when it holds
    /// one. The claiming connection is linked to the enrolment after the row
    /// matches, so a later revoke of that enrolment clears its grant.
    pub fn vault_enrolment_claim(
        &self,
        connection: u64,
        enrolment: &str,
        purpose: &str,
    ) -> Option<forge_workspace::VaultClaim> {
        let fence = self.workspace.vault_enrol_clear_seq();
        let claim = self.workspace.vault_enrolment_claim(enrolment, purpose)?;
        self.workspace.vault_record_enrolment_claim(connection, enrolment, fence);
        Some(claim)
    }

    /// Record a connection as open, so a grant may be issued to it.
    pub fn register_vault_connection(&self, connection: u64) {
        self.workspace.register_vault_connection(connection);
    }

    /// Drop a closed connection's vault enrolment grant and links.
    pub fn forget_vault_connection(&self, connection: u64) {
        self.workspace.forget_vault_connection(connection);
    }

    /// Whether a claimed enrolment still holds its vault purpose row. Each
    /// rotation delivery re-checks it, so a revoked device's open connection
    /// stops hearing tokens at once.
    pub fn vault_claim_holds(&self, id: &str) -> bool {
        self.workspace.vault_claim_holds(id)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use forge_workspace::Command;

    use super::*;

    /// **An unmatched claim links nothing.** A claim naming an id the store
    /// does not hold answers `None` and must not record a link, so a later
    /// revoke of that id cannot strip the claimant's grant.
    #[test]
    fn an_unmatched_claim_links_nothing() {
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
        let unknown = uuid::Uuid::new_v4();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        assert!(
            surface.vault_enrolment_claim(7, &unknown.to_string(), "vault").is_none(),
            "an unknown id matches no row",
        );

        workspace.test_grant_vault_enrolment(9);
        workspace
            .dispatch(Command::BiometricRevoke {
                enrolment: unknown,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the revoke routes");
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(Command::VaultEnrolmentMaterial { respond: Some(sender), initiator: Some(7) })
            .expect("the material routes");
        assert!(
            receiver.try_recv().expect("answered").is_some(),
            "the unmatched claim linked nothing, so connection 7 keeps its grant",
        );
    }
}
