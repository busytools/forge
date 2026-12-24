//! The shipped assets: the 104 skills and 34 agent definitions forge ships,
//! the wizard's template, and the orchestrator charter, with the tables that
//! name them - and the skill runtime machinery the claude-headless port
//! consumes (the port pins this crate; the consumer lands with the port round;
//! see [`runtime`]).
//!
//! **The embedded asset is the source of truth** (hard rule 28). The
//! claude-headless port serves the shipped skills from these bytes,
//! materialising them under its temp base, and forge no longer installs skill
//! directories at boot (`forge-workspace`'s boot sweep removes the copies
//! earlier versions installed). The agent definitions are still installed at
//! boot: `forge-workspace`'s installer compares the installed copy byte for
//! byte and rewrites only what differs. This crate owns those bytes and the
//! catalogue that lists them, plus the skill machinery: catalogue lookup,
//! prompt derivation, materialisation, the listing renderer, the
//! slash-command rows and `skillOverrides`. It owns no installation and no
//! path policy - `forge-workspace` carries the agent installer and the skill
//! sweep, and boots read the tables here through it.

mod agents;
mod charter;
mod skills;

/// The skill machinery: catalogue, prompt derivation, materialisation, the
/// listing renderer, the slash-command rows, `skillOverrides` and suggestions.
/// Callers pass their own settings view and shell runner; materialisation
/// reads the temp base and runs `git` for its repository check.
pub mod runtime;

pub use agents::{ShippedAgent, shipped_agents};
pub use charter::DEFAULT_ORCHESTRATOR_CHARTER;
pub use skills::{HANDOFF_SKILL, ShippedSkill, retired_skills, shipped_skills};
