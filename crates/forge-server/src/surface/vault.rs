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
        let claim = self.workspace.vault_enrolment_claim(enrolment, purpose)?;
        self.workspace.vault_record_enrolment_claim(connection, enrolment);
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
