//! Thread-session shared types: tag constants, status snapshot,
//! and the `thread_tag()` helper used by every crate that needs
//! to format a thread's `{"type":"tag","tag":"forge:thread:<label>"}`
//! JSONL row consistently.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::runtime::SessionLifecycleState;

/// Prefix shared by every thread session's tag. The full tag is
/// formatted as `forge:thread:<label>` via [`thread_tag`].
pub const FORGE_THREAD_TAG_PREFIX: &str = "forge:thread:";

/// Reserved label for a project's orchestrator seat, addressed as the
/// `label` of an `agents__send_message` target. `agents__spawn`
/// rejects it so no live thread can shadow the keyword.
pub const ORCHESTRATOR_LABEL: &str = "orchestrator";

/// Format a thread session's tag value: `forge:thread:<label>`.
/// Used at spawn (writer side) and at scan (reader side).
pub fn thread_tag(label: &str) -> String {
    format!("{FORGE_THREAD_TAG_PREFIX}{label}")
}

/// Liveness of a thread session in the workspace's `live_threads`
/// map. `Spawning` is the brief window between
/// `Command::SpawnThread` dispatch and the new session's
/// `Connected` event. `Failed` is set when spawn / resume fails
/// terminally - claude rejected the resume (e.g.,
/// `No conversation found`), the subprocess exited non-zero, or
/// the connection broke before `Connected` fired. The
/// human-readable reason lives on the sibling `diagnostic` field
/// of [`ThreadStatus`] / `ThreadEntry`; keeping it off the enum
/// preserves the `Copy` bound that every match site relies on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThreadLiveness {
    Spawning,
    Running,
    Failed,
    /// The thread's subprocess died while it was up and its supervisor is
    /// bringing it back. Not live: the label is free for that resume.
    Restarting,
}

/// Snapshot of one thread. Carried by `agents__list` and threaded
/// through `SessionUpdate::ThreadStatusChanged` for a view to render.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadStatus {
    pub label: String,
    pub charter: String,
    pub status: ThreadLiveness,
    /// The session id the thread runs, or last ran, under.
    pub session_id: String,
    /// The slot the thread fills, which is what addresses it.
    pub slot: crate::SessionSlot,
    pub spawned_at: SystemTime,
    /// The slot of the caller that issued the `agents__spawn` call.
    /// In v1 this is always the project's orchestrator; field exists
    /// pre-baked for v2 thread-spawn-from-thread (currently gated).
    pub spawned_by: crate::SessionSlot,
    /// Human-readable failure reason when `status == Failed` (the
    /// first line of claude's stderr, or the error variant name when
    /// stderr was empty). `None` when the thread isn't in `Failed`
    /// state or no diagnostic could be captured. The Projects pane
    /// renders this as a dim sub-row beneath the thread label so the
    /// user can tell at a glance whether the failure is recoverable
    /// (e.g., "No conversation found" -> fresh spawn flow kicks in)
    /// or terminal (e.g., spawn binary missing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
    /// Which heal attempt is next when `status == Restarting`: 1 for the
    /// first restart after the death. `None` for every other status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heal_attempt: Option<u32>,
    /// When that attempt fires. `None` when no attempt is scheduled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heal_next_at: Option<SystemTime>,
    /// What the thread's session is doing right now, on the axis
    /// `status` does not answer: `status` is the spawn outcome and does
    /// not track turn activity, so a thread idle for an hour still reads
    /// `Running` there; it moves only on a death, a heal or a failure.
    ///
    /// `None` means **this path does not derive activity**, not that
    /// activity is unknown - do not project a state from it. Activity is
    /// derived by the status snapshot `agents__list` and the
    /// `agents__spawn` reply read; a heal's restarting
    /// `SessionUpdate::ThreadStatusChanged` carries the same snapshot,
    /// while its failed and running transitions and other event paths
    /// leave it `None`.
    ///
    /// `LoggedOut` has no producer anywhere in the tree. `AuthRequired`
    /// is derived, from the typed signals the CLI sends for an
    /// authentication failure - an assistant message's error, or a retry
    /// frame naming that class - with the `TurnError` envelope's text as
    /// a fallback (busytools/forge#1201).
    ///
    /// Two limits inherited from the signals this reads, not from the
    /// derivation: `Running` does not tell a live turn apart from a
    /// thread that died mid-turn, because subprocess death reaches no
    /// terminal path and so never clears `turn_pending`
    /// (busytools/forge#643). And a turn queued behind another reads
    /// `Idle` until its first token, because `turn_pending` is a bool
    /// that the first `Result` clears (busytools/forge#671). Treat this
    /// as "what forge last observed", never as proof of life.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<SessionLifecycleState>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_tag_concatenates_prefix_and_label() {
        assert_eq!(thread_tag("reviewer"), "forge:thread:reviewer");
    }

    #[test]
    fn thread_tag_allows_unicode_labels() {
        assert_eq!(thread_tag("résumé"), "forge:thread:résumé");
    }

    #[test]
    fn thread_tag_empty_label_yields_bare_prefix() {
        // Empty-label validation happens at the spawn tool gate, not
        // at the format helper. The helper produces what it produces.
        assert_eq!(thread_tag(""), "forge:thread:");
    }

    #[test]
    fn thread_prefix_constant_value() {
        assert_eq!(FORGE_THREAD_TAG_PREFIX, "forge:thread:");
    }

    #[test]
    fn thread_liveness_failed_is_copy_unit_variant() {
        // Failed stays a unit variant so the enum keeps `Copy`. The
        // human-readable diagnostic lives on ThreadStatus's sibling
        // field, not inside the variant. The Copy bound matters
        // because every existing match site (and `matches!` invocation)
        // moves the value into the match arm; converting to a tuple
        // variant would ripple through ~10 sites.
        fn requires_copy<T: Copy>(_: T) {}
        requires_copy(ThreadLiveness::Failed);
        assert!(matches!(ThreadLiveness::Failed, ThreadLiveness::Failed));
    }

    /// A restarting row carries the attempt and the instant the next one
    /// fires, so a client can say "restarting, attempt 2 of 3" without
    /// counting anything itself.
    #[test]
    fn a_restarting_status_carries_its_attempt_and_next_stamp() {
        let next_at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_790_000_000);
        let status = ThreadStatus {
            label: "reviewer".into(),
            charter: "be sharp".into(),
            status: ThreadLiveness::Restarting,
            session_id: "uuid-1".into(),
            slot: crate::SessionSlot::new("me", "forge", "reviewer"),
            spawned_at: SystemTime::UNIX_EPOCH,
            spawned_by: crate::SessionSlot::orchestrator("me", "forge"),
            diagnostic: None,
            activity: None,
            heal_attempt: Some(2),
            heal_next_at: Some(next_at),
        };
        let json = serde_json::to_value(&status).expect("serialize");
        assert_eq!(json["status"], serde_json::json!("Restarting"));
        assert_eq!(json["heal_attempt"], serde_json::json!(2), "the attempt the row names");
        assert_eq!(
            json["heal_next_at"]["secs_since_epoch"],
            serde_json::json!(1_790_000_000_u64),
            "when the next attempt fires",
        );
    }

    #[test]
    fn thread_status_diagnostic_round_trips_through_serde() {
        let status = ThreadStatus {
            label: "reviewer".into(),
            charter: "be sharp".into(),
            status: ThreadLiveness::Failed,
            session_id: "uuid-1".into(),
            slot: crate::SessionSlot::new("me", "forge", "reviewer"),
            spawned_at: SystemTime::UNIX_EPOCH,
            spawned_by: crate::SessionSlot::orchestrator("me", "forge"),
            diagnostic: Some("No conversation found".into()),
            activity: Some(SessionLifecycleState::Attention),
            heal_attempt: None,
            heal_next_at: None,
        };
        let json = serde_json::to_string(&status).expect("serialize");
        let back: ThreadStatus = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.diagnostic.as_deref(), Some("No conversation found"));
        assert_eq!(back.status, ThreadLiveness::Failed);
        assert_eq!(back.activity, Some(SessionLifecycleState::Attention));
    }
}
