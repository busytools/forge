//! `vault_state()`, `vault_enrolment_claim()` and `vault_claim_holds()`: the
//! shared vault session's lock state and idle bound, a claimed enrolment's
//! refresh token and whether its vault purpose row survives.

use super::ViewSurface;

impl ViewSurface {
    /// The shared vault session's state, or `None` when no `[vault]` is
    /// configured.
    pub fn vault_state(&self) -> Option<forge_workspace::VaultState> {
        self.workspace.vault_state()
    }

    /// **An enrolment claim**: `Some` whenever this device's purpose row
    /// exists, carrying the refresh token the session holds now when it holds
    /// one.
    pub fn vault_enrolment_claim(
        &self,
        enrolment: &str,
        purpose: &str,
    ) -> Option<forge_workspace::VaultClaim> {
        self.workspace.vault_enrolment_claim(enrolment, purpose)
    }

    /// Whether a claimed enrolment still holds its vault purpose row. Each
    /// rotation delivery re-checks it, so a revoked device's open connection
    /// stops hearing tokens at once.
    pub fn vault_claim_holds(&self, id: &str) -> bool {
        self.workspace.vault_claim_holds(id)
    }
}
