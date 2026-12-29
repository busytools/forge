//! Identifiers + the `SessionTarget` enum used to address sessions.

// `SessionSlot` lives in forge-primitives so the same routing key
// flows through the view → workspace → agent layers without each crate
// growing its own near-identical newtype. Re-exported here so call
// sites continue to import via `forge_workspace::SessionSlot`.
pub use forge_primitives::SessionSlot;

// `ProjectKey` lives in forge-primitives for the same reason
// `SessionSlot` does: it addresses a project across the workspace and
// a view, both of which key their own maps on it. Re-exported here so
// call sites continue to import via `forge_workspace::ProjectKey`.
pub use forge_primitives::ProjectKey;

/// What [`crate::Workspace::get_agent_handle`] should hand back.
#[derive(Clone, Debug)]
pub enum SessionTarget {
    /// The orchestrator of the fallback project: the alphabetically-first
    /// project overall.
    Default,
    /// Open the orchestrator of the project whose `name` matches the given
    /// string in `forge.toml`. Errors with `ProjectNotFound` if no
    /// such name exists.
    Named(String),
    /// A specific session slot, resumed under the id the store holds
    /// for it. Used by the click-to-resume flow in the Projects pane
    /// and by `Workspace::spawn_session`.
    Session(SessionSlot),
    /// Spawn a FRESH session in `slot`'s project, bypassing the
    /// orchestrator-resume path. Used by the threads host-native tools so a thread is always
    /// a brand-new session, not a resume of the project's existing
    /// orchestrator. The caller has already recorded the id it minted for the
    /// slot, so the child adopts exactly that one.
    ///
    /// `cwd` is the tree the fresh session runs in when the spawn
    /// pointed it somewhere other than the project's own path (a
    /// thread's own `cwd`); `None` is the project path, exactly as
    /// before.
    FreshInProject { slot: SessionSlot, cwd: Option<std::path::PathBuf> },
}
