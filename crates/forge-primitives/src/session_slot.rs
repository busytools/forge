//! `SessionSlot` - the `(org, project, label)` triple that names a
//! session, and the routing key the view <-> workspace boundary
//! addresses one session task by.
//!
//! The triple names the slot; the session id names the occupant. A
//! slot is stable for the life of a project's orchestrator session or a
//! thread's: `/new`, `/resume` and a restart swap the occupant and
//! leave the slot alone.
//!
//! Lives in forge-primitives so the same routing key flows through
//! every layer (view, workspace, agent) without each crate growing its
//! own near-identical newtype.

use crate::threads::ORCHESTRATOR_LABEL;

/// The `(org, project, label)` triple naming one session. `org` and
/// `project` are the `forge.toml` names - the same pair the redb
/// `sessions` table is keyed by - and `label` carries the role:
/// [`ORCHESTRATOR_LABEL`] for a project's orchestrator, the thread's
/// own label otherwise.
#[derive(Clone, Debug, Hash, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SessionSlot {
    org: String,
    project: String,
    label: String,
}

impl SessionSlot {
    pub fn new(
        org: impl Into<String>,
        project: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self { org: org.into(), project: project.into(), label: label.into() }
    }

    /// A project's orchestrator slot.
    pub fn orchestrator(org: impl Into<String>, project: impl Into<String>) -> Self {
        Self::new(org, project, ORCHESTRATOR_LABEL)
    }

    /// A thread's slot: its project plus the label that names it.
    pub fn thread(
        org: impl Into<String>,
        project: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self::new(org, project, label)
    }

    /// A slot from a label that may be absent, `None` meaning the
    /// project's orchestrator. The shape the cron and Gotify routers hold,
    /// where a durable entry's `team_role` names a thread or nothing.
    pub fn for_label(org: &str, project: &str, label: Option<&str>) -> Self {
        match label {
            Some(label) => Self::new(org, project, label),
            None => Self::orchestrator(org, project),
        }
    }

    pub fn org(&self) -> &str {
        &self.org
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn is_orchestrator(&self) -> bool {
        self.label == ORCHESTRATOR_LABEL
    }

    /// The slot's display string, `org/project/label`. For tracing and
    /// for the few surfaces that need one string to render; it is not
    /// a key and nothing parses it back.
    pub fn display(&self) -> String {
        format!("{}/{}/{}", self.org, self.project, self.label)
    }

    /// Test-only constructor for fixtures across crate boundaries
    /// (workspace, server and harness tests), where a fixture wants a
    /// distinct slot from one opaque name. Gated behind the
    /// `test-helpers` Cargo feature so production builds don't carry
    /// the helper.
    #[cfg(feature = "test-helpers")]
    pub fn from_str_for_test(s: impl Into<String>) -> Self {
        Self::thread("TestOrg", "test-project", s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reserved label is the one `for_label(None)` resolves to, and
    /// `is_orchestrator` is the single predicate every caller asks.
    #[test]
    fn the_orchestrator_constructor_resolves_as_the_project_seat() {
        let seat = SessionSlot::orchestrator("Busytools", "forge");
        assert!(seat.is_orchestrator());
        assert_eq!(seat.label(), crate::ORCHESTRATOR_LABEL);
        assert_eq!(seat.label(), "orchestrator");
        assert_eq!(SessionSlot::for_label("Busytools", "forge", None), seat);
        assert!(!SessionSlot::thread("Busytools", "forge", "steward").is_orchestrator());
    }
}
