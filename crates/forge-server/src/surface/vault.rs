//! `vault_state()`: the shared vault session's lock state and idle bound.

use super::ViewSurface;

impl ViewSurface {
    /// The shared vault session as the settings page draws it, or `None` when
    /// no `[vault]` is configured.
    pub fn vault_state(&self) -> Option<forge_workspace::VaultState> {
        self.workspace.vault_state()
    }

    /// **An enrolment claim**: the refresh token the session holds now when
    /// this device's purpose row exists, `None` otherwise.
    pub fn vault_enrolment_claim(&self, enrolment: &str, purpose: &str) -> Option<String> {
        self.workspace.vault_enrolment_claim(enrolment, purpose)
    }
}
