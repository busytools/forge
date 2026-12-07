//! The forge-authored skill assets, one constant per asset.
//!
//! The body each constant carries is the source of truth hard rule 28 names:
//! `handoff::SHIPPED_SKILLS` installs it, and the installed copy is compared
//! byte for byte. The three pre-existing bodies stay as `include_str!`
//! constants in `handoff.rs` because their pinning tests name those
//! constants.

/// The intake router: classifies an ask and names the workflow.
pub(crate) const FORGE_ROUTER: &str = include_str!("skills/forge-router/SKILL.md");

/// The orchestrator workflow: a project as its own seat.
pub(crate) const FORGE_ORCHESTRATE: &str = include_str!("skills/forge-orchestrate/SKILL.md");

/// The thread workflow: one line of work end to end.
pub(crate) const FORGE_THREAD: &str = include_str!("skills/forge-thread/SKILL.md");

/// The build workflow: one change built or debugged.
pub(crate) const FORGE_BUILD: &str = include_str!("skills/forge-build/SKILL.md");

/// The review workflow: adversarial verification of a change.
pub(crate) const FORGE_REVIEW: &str = include_str!("skills/forge-review/SKILL.md");

/// The intake brief and the cut row.
pub(crate) const FORGE_CUT_BRIEF: &str = include_str!("skills/forge-cut-brief/SKILL.md");

/// A thread's open, kick, wind-down and despawn.
pub(crate) const FORGE_THREAD_LIFECYCLE: &str =
    include_str!("skills/forge-thread-lifecycle/SKILL.md");

/// The board sweep.
pub(crate) const FORGE_BOARD_SWEEP: &str = include_str!("skills/forge-board-sweep/SKILL.md");

/// A package handed to another project's agent.
pub(crate) const FORGE_PEER_HANDOFF: &str = include_str!("skills/forge-peer-handoff/SKILL.md");

/// Quick triage of an incident.
pub(crate) const FORGE_INCIDENT_TRIAGE: &str =
    include_str!("skills/forge-incident-triage/SKILL.md");

/// The spec and the implementation plan.
pub(crate) const FORGE_SPEC: &str = include_str!("skills/forge-spec/SKILL.md");

/// The spec or plan readiness audit.
pub(crate) const FORGE_PLAN_AUDIT: &str = include_str!("skills/forge-plan-audit/SKILL.md");

/// The orchestrator's anchor on a handed-over cut.
pub(crate) const FORGE_ANCHOR: &str = include_str!("skills/forge-anchor/SKILL.md");

/// The deferred question, the merge and the close.
pub(crate) const FORGE_LAND: &str = include_str!("skills/forge-land/SKILL.md");
