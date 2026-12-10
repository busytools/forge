//! `dictate()`: models and preflight state.

use std::path::PathBuf;

use forge_primitives::SessionSlot;
use forge_workspace::DictateSnapshot;

use super::ViewSurface;

/// Dictation's preflight state: what the preflight screen draws.
pub struct DictateView {
    /// Whether `[dictate] enabled` is set. **Carried rather than inferred
    /// from an empty `models` list**: the list is empty for a switched-off
    /// section AND for a `DictateSnapshot::default()`, so a reader asserting
    /// the cause from the value reports a healthy configuration as switched
    /// off - or a switched-off one as healthy - with nothing to say which.
    pub enabled: bool,
    /// Per-model fetch and load progress.
    pub snapshot: DictateSnapshot,
    /// Where the dictation models land. `None` when the platform has no
    /// usable cache directory and none was configured.
    pub models_dir: Option<PathBuf>,
}

impl ViewSurface {
    /// The connection that was streaming a take for `key` has gone: a take
    /// still capturing is dropped and its seat freed for the next one; a take
    /// already submitted is left to land.
    ///
    /// Answers whether an ABANDON was delivered to a capture: a channel that
    /// already holds an ending took nothing here, so a caller's line must not
    /// call the take dropped. A submitted take's words are the seat's until
    /// they are sent, and the record re-hands them to the page that comes
    /// back.
    ///
    /// A connection's own lifecycle rather than a user action, which is why
    /// it is a verb here and not a command: nothing a view dispatches means
    /// "the client went away".
    pub fn dictate_close(&self, key: &SessionSlot, initiator: u64) -> bool {
        self.workspace.dictate_close(key, initiator)
    }

    /// The axes a client that captures starts on and resets to: the
    /// `[dictate]` keys over the crate's own defaults.
    pub fn dictate_axes(&self) -> forge_workspace::DictateAxes {
        self.workspace.dictate_axes()
    }

    /// Push one frame of client-captured audio into a seat's live take,
    /// answering whether the samples were kept. The take must belong to
    /// `initiator`: a seat's live take can be another connection's, and its
    /// audio is not the pushing connection's to feed.
    ///
    /// A data plane rather than a command: a client sends this ~50 times a
    /// second for as long as it talks, and the command bus's dispatch is
    /// for the actions a view takes on the user's behalf, not for the
    /// audio itself.
    pub fn dictate_push(&self, key: &SessionSlot, samples: &[f32], initiator: Option<u64>) -> bool {
        self.workspace.dictate_push(key, samples, initiator)
    }

    /// [`Self::dictate_push`] for the read-aloud recording, which belongs to
    /// no seat: the same data plane, kept only where the recording is the
    /// pushing connection's.
    pub fn dictate_read_aloud_push(&self, samples: &[f32], initiator: Option<u64>) -> bool {
        self.workspace.read_aloud_push(samples, initiator)
    }

    pub fn dictate(&self) -> DictateView {
        DictateView {
            enabled: self.workspace.dictate_enabled(),
            snapshot: self.workspace.dictate_snapshot(),
            models_dir: self.workspace.dictate_models_dir(),
        }
    }

    /// The models page's whole read: the pinned models, the catalogue
    /// check, what the feed proposes, and every row it carries.
    ///
    /// Read when the page subscribes and again from each
    /// [`forge_workspace::SessionUpdate::DictateModelsChanged`]; the
    /// check it reports on is started by the core at boot and by
    /// `Command::DictateCatalogueCheck`.
    pub fn dictate_models(&self) -> forge_workspace::catalogue::DictateModelsSnapshot {
        self.workspace.dictate_models()
    }

    /// The `[dictate] bind` key, as `forge.toml` declares it. A client
    /// draws the keyboard the record carries rather than hardcoding one.
    pub fn dictate_bind(&self) -> forge_workspace::DictateBind {
        self.workspace.dictate_bind()
    }

    /// How a press maps onto a take, as `forge.toml` declares it.
    pub fn dictate_mode(&self) -> forge_workspace::DictateMode {
        self.workspace.dictate_mode()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// Catches either field being read from a source other than the call
    /// it replaces - the models directory comes off the config rather
    /// than the platform default, so bypassing it leaves the first-run
    /// note naming the wrong path.
    #[test]
    fn dictate_agrees_with_the_calls_it_replaces() {
        let (workspace, _dir) = crate::surface::testing::workspace();

        let view = ViewSurface::new(Arc::clone(&workspace)).dictate();

        assert_eq!(view.snapshot, workspace.dictate_snapshot(), "the snapshot is the call's own");
        assert_eq!(view.snapshot.models.len(), 2, "dictation is on, so the snapshot is not empty");
        assert_eq!(
            view.models_dir,
            workspace.dictate_models_dir(),
            "the models directory is the config's answer",
        );
        assert_eq!(
            view.models_dir,
            Some(PathBuf::from("/tmp/forge-dictate-models")),
            "the configured directory is the one reported, not the platform default",
        );
    }
}
