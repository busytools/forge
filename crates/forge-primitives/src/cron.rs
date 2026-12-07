//! Durable forge-cron wire types.
//!
//! A forge cron is a scheduled prompt that fires into a project's
//! session and survives forge restarts. It lives in the
//! `mcp__forge__cron__*` tool family alongside the agents family. The
//! list persists to the machine-local redb store for restart
//! durability; the single-instance boot guard makes one forge process
//! per config dir the sole writer, so the in-process mutex (not the
//! store) is the serialization point.
//!
//! These are pure data shapes - the parsing, due-check, and catch-up
//! math live in `forge-workspace::mcp::cron`, and the persistence in
//! `forge-workspace::store::cron`.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

/// Identifier for a durable forge cron entry. Minted at create time
/// (a UUIDv4 in the `cron__create` handler) and used by `cron__delete`
/// to address an entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct CronId(pub String);

impl CronId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for CronId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for CronId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for CronId {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

/// What schedule drives a cron.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CronKind {
    /// A 5-field cron expression evaluated at minute granularity.
    /// After each fire `next_fire` advances to the next matching slot.
    Recurring(String),
    /// A one-shot fire at the given instant. After firing the entry
    /// self-deletes. `next_fire` mirrors this instant.
    Once(SystemTime),
}

/// One persisted forge cron. The scheduler's due-check reads
/// `next_fire` uniformly for both kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronEntry {
    pub id: CronId,
    /// forge.toml project NAME this cron belongs to and fires into.
    /// Delivery resolves it against the running project orchestrators (the
    /// live path) or `Command::SpawnProject { project_name }` (the
    /// spawn-to-fire path), so it is the human-facing name, not the
    /// directory-derived `ProjectKey` hash.
    pub project_name: String,
    pub kind: CronKind,
    pub prompt: String,
    /// Short human "what/why" for the job, supplied at `cron__create`.
    /// `None` for legacy entries stored before this field existed; the
    /// renderer falls back to the prompt's first line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub created_at: SystemTime,
    /// Last instant this cron actually fired. `None` until the first
    /// fire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fire: Option<SystemTime>,
    /// Absolute instant of the next scheduled fire. For `Once` this
    /// equals the kind's instant.
    pub next_fire: SystemTime,
    /// The label half of the slot that owns this cron: `None` for an
    /// orchestrator's (also every seeded / legacy entry), `Some(label)` for a
    /// thread's. The project name carries the other half, so this routes
    /// the fire to its slot and scopes `cron__list` / `cron__delete` to
    /// it. The name is the store's, kept because the field is serialized
    /// and a rename would silently re-key every persisted thread cron to
    /// its orchestrator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_role: Option<String>,
    /// Whether a fire may wake a sleeping owner. False is for a job that
    /// must not wake a sleeping owner: a tick that finds the owner
    /// asleep is skipped and the entry stays due, so the next session start
    /// (or a tick while it is awake) delivers it. `default` reads a legacy
    /// entry as waking, which is what it did before the field existed.
    #[serde(default = "wake_default")]
    pub wake: bool,
}

/// A cron written before `wake` existed woke its owner, its only behaviour.
fn wake_default() -> bool {
    true
}

/// The schedule a fired prompt came from, keyed by the prompt's own id.
///
/// **The row itself carries this pairing on both paths**: the live frame
/// attaches it as its `cron` field, and a conversation read attaches the same
/// record to the row it replays - the prose is the prompt and never the
/// schedule, so the fire is remembered under the prompt's id at dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronName {
    /// The entry that fired.
    pub cron_id: String,
    /// The entry's description, `None` for one registered without.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn epoch(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn cron_id_round_trips_through_string() {
        let id = CronId::from("abc-123");
        assert_eq!(id.as_str(), "abc-123");
        assert_eq!(id.to_string(), "abc-123");
        assert_eq!(CronId::new("x").0, "x");
    }

    #[test]
    fn recurring_entry_serde_round_trips() {
        let entry = CronEntry {
            id: CronId::from("id-1"),
            project_name: "forge".to_owned(),
            kind: CronKind::Recurring("0 9 * * *".to_owned()),
            prompt: "stand-up summary".to_owned(),
            description: Some("Morning summary".to_owned()),
            created_at: epoch(1_700_000_000),
            last_fire: None,
            next_fire: epoch(1_700_032_400),
            team_role: None,
            wake: true,
        };
        let json = serde_json::to_string(&entry).expect("serialize");
        assert!(json.contains("Morning summary"), "a set description serializes");
        let back: CronEntry = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(entry, back);
    }

    #[test]
    fn once_entry_serde_round_trips() {
        let entry = CronEntry {
            id: CronId::from("id-2"),
            project_name: "airmail".to_owned(),
            kind: CronKind::Once(epoch(1_700_100_000)),
            prompt: "deploy".to_owned(),
            description: None,
            created_at: epoch(1_700_000_000),
            last_fire: Some(epoch(1_700_050_000)),
            next_fire: epoch(1_700_100_000),
            team_role: None,
            wake: true,
        };
        let json = serde_json::to_string(&entry).expect("serialize");
        assert!(!json.contains("description"), "an absent description is skipped");
        let back: CronEntry = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(entry, back);
    }

    #[test]
    fn legacy_entry_without_description_deserializes_to_none() {
        // A cron persisted before `description` existed must still load.
        let json = r#"{
            "id": "legacy-1",
            "project_name": "forge",
            "kind": {"Recurring": "0 9 * * *"},
            "prompt": "stand-up",
            "created_at": {"secs_since_epoch": 1700000000, "nanos_since_epoch": 0},
            "next_fire": {"secs_since_epoch": 1700032400, "nanos_since_epoch": 0}
        }"#;
        let back: CronEntry = serde_json::from_str(json).expect("legacy deserialize");
        assert_eq!(back.description, None);
        assert!(back.wake, "an entry written before `wake` woke its owner");
    }
}
