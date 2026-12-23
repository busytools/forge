//! The document hand-off's parked ask: one document handed to the reader,
//! held until their answer.
//!
//! Mirrors [`crate::browser`]'s relay shape rather than inventing a second
//! parked one: [`Workspace::hand_off_document`] registers the call and
//! awaits its ending; a client answers **not now** to decline, and the
//! viewer's **approve** or **feedback**, or the dock card's **Approve**
//! without opening, releases it - filing any draft comments first - with the
//! decision and the note the reader gave.
//! **The ask parks whether or not a client is attached**: a client that
//! attaches later reads it from the seat's `pending_asks`, and the call
//! waits for its answer.

use std::collections::HashMap;
use std::sync::Arc;

use forge_primitives::document::{DocumentHandOffAsk, DocumentHandOffEnding};
use tokio::sync::oneshot;

use crate::SessionSlot;
use crate::protocol::SessionUpdate;
use crate::workspace::Workspace;

/// One parked call, under its id: who handed it, the ask as the read
/// surface carries it, and the sender the awaiting tool holds.
pub(crate) struct ParkedDocument {
    pub(crate) seat: SessionSlot,
    pub(crate) ask: DocumentHandOffAsk,
    sender: oneshot::Sender<DocumentHandOffEnding>,
}

/// The document hand-off registry: the parked calls under their ids, plus a
/// per-seat epoch bumped whenever the seat's parked calls are swept.
///
/// Both share one lock because a hand-off registers after an awaiting read:
/// its seat's epoch is captured before the await, and registration inserts
/// only while the epoch is unchanged under this same lock, so a teardown
/// sweep during the read leaves nothing parked for a later occupant to
/// inherit.
#[derive(Default)]
pub(crate) struct DocumentHandOffRegistry {
    pub(crate) parked: HashMap<uuid::Uuid, ParkedDocument>,
    epochs: HashMap<SessionSlot, u64>,
}

impl Workspace {
    /// The seat's current hand-off epoch, captured before a read that
    /// awaits so registration can tell whether the seat was swept meanwhile.
    fn document_handoff_epoch(&self, seat: &SessionSlot) -> u64 {
        self.document_handoffs.lock().epochs.get(seat).copied().unwrap_or(0)
    }

    /// Hold a document hand-off for the reader, and hand back its id plus
    /// the receiver the caller awaits.
    ///
    /// **The park is unconditional.** Whether a client is attached when the
    /// ask is raised does not decide it: the ask waits for the person, and a
    /// client that attaches later reads it from the seat's `pending_asks`.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn register_document_hand_off(
        &self,
        seat: &SessionSlot,
        path: &str,
        reviewable: bool,
        reason: &str,
    ) -> (uuid::Uuid, oneshot::Receiver<DocumentHandOffEnding>) {
        let (id, receiver) = {
            let id = uuid::Uuid::new_v4();
            let (sender, receiver) = oneshot::channel();
            let ask = DocumentHandOffAsk {
                id,
                path: path.to_owned(),
                reviewable,
                reason: reason.to_owned(),
            };
            let mut registry = self.document_handoffs.lock();
            registry.parked.insert(id, ParkedDocument { seat: seat.clone(), ask, sender });
            self.announce_document_hand_off(seat, id, path, reviewable, reason);
            (id, receiver)
        };
        self.note_ask(seat);
        (id, receiver)
    }

    /// Park a document hand-off only while `epoch` is still the seat's
    /// current epoch: `None` when the seat's asks were abandoned
    /// since `epoch` was captured (a teardown while the document was being
    /// read), so the caller parks nothing and no later occupant inherits an
    /// ask it never raised.
    pub(crate) fn register_document_hand_off_at_epoch(
        &self,
        seat: &SessionSlot,
        path: &str,
        reviewable: bool,
        reason: &str,
        epoch: u64,
    ) -> Option<(uuid::Uuid, oneshot::Receiver<DocumentHandOffEnding>)> {
        let (id, receiver) = {
            let id = uuid::Uuid::new_v4();
            let (sender, receiver) = oneshot::channel();
            let ask = DocumentHandOffAsk {
                id,
                path: path.to_owned(),
                reviewable,
                reason: reason.to_owned(),
            };
            let mut registry = self.document_handoffs.lock();
            if registry.epochs.get(seat).copied().unwrap_or(0) != epoch {
                return None;
            }
            registry.parked.insert(id, ParkedDocument { seat: seat.clone(), ask, sender });
            self.announce_document_hand_off(seat, id, path, reviewable, reason);
            (id, receiver)
        };
        self.note_ask(seat);
        Some((id, receiver))
    }

    /// Tell attached views the ask is parked. The caller holds the registry
    /// lock so the pending frame is queued before any sweep's resolved frame
    /// for the same ask.
    fn announce_document_hand_off(
        &self,
        seat: &SessionSlot,
        id: uuid::Uuid,
        path: &str,
        reviewable: bool,
        reason: &str,
    ) {
        // Delivered to whoever is attached; the send's report on whether an
        // answering subscriber took it no longer decides the hand-off.
        let _ = self.update_sender().send_answering(SessionUpdate::DocumentHandOffPending {
            key: seat.clone(),
            id,
            path: path.to_owned(),
            reviewable,
            reason: reason.to_owned(),
        });
    }

    /// Whether a hand-off with this id is still registered to `seat`,
    /// without removing it - the read the dispatch guard makes before an
    /// answer.
    pub(crate) fn document_handoff_waiting(&self, id: uuid::Uuid, seat: &SessionSlot) -> bool {
        self.document_handoffs.lock().parked.get(&id).is_some_and(|held| &held.seat == seat)
    }

    /// Remove a parked hand-off, answer its waiter, and tell every view it
    /// is gone. `false` when the id is not this seat's to resolve.
    pub(crate) fn resolve_document_hand_off(
        &self,
        id: uuid::Uuid,
        seat: &SessionSlot,
        ending: DocumentHandOffEnding,
    ) -> bool {
        let mut registry = self.document_handoffs.lock();
        if !registry.parked.get(&id).is_some_and(|held| &held.seat == seat) {
            return false;
        }
        let Some(held) = registry.parked.remove(&id) else { return false };
        drop(registry);
        let _ = held.sender.send(ending.clone());
        let _ = self.update_sender().send(SessionUpdate::DocumentHandOffResolved {
            key: held.seat,
            id,
            ending,
        });
        true
    }

    /// End every document hand-off `seat` still holds as abandoned, and
    /// bump the seat's epoch so a hand-off still reading its document
    /// cannot register for the gone seat afterwards.
    ///
    /// **A parked hand-off outlives the session that raised it.** The blocked
    /// tool handler is a detached control task, so its future is not dropped
    /// when the session goes and the caller's own drop never fires; this
    /// sweep answers it, tells every view the card is over, and keeps a later
    /// occupant of the slot from inheriting a hand-off it never raised.
    pub(crate) fn abandon_document_handoffs(&self, seat: &SessionSlot) {
        let ids: Vec<uuid::Uuid> = {
            let mut registry = self.document_handoffs.lock();
            let epoch = registry.epochs.entry(seat.clone()).or_insert(0);
            *epoch = epoch.saturating_add(1);
            registry
                .parked
                .iter()
                .filter(|(_, held)| &held.seat == seat)
                .map(|(id, _)| *id)
                .collect()
        };
        for id in ids {
            self.resolve_document_hand_off(id, seat, DocumentHandOffEnding::Abandoned);
        }
    }

    /// Hand one document to the reader: read it out of `seat`'s session
    /// tree, its project's configured `document_roots`, or the seat's
    /// documents root (the remembered launch root when present, else the
    /// project's live derived root), ask the clients drawing that seat to
    /// open it, and park until the reader answers.
    ///
    /// The seat's resolution snapshot, the byte ceiling and the whole-file
    /// read all run on the blocking pool; registration then checks the
    /// seat's captured epoch under the registry lock.
    ///
    /// **The answer is a decision, not the open.** The reader accepts,
    /// reads and comments; the viewer's approve or feedback, or the dock
    /// card's Approve without opening, releases the call with the decision,
    /// note and filed review, `NotNow` releases it with their decline, and
    /// the waiter's own drop with [`DocumentHandOffEnding::Abandoned`]. A
    /// refused read raises nothing and parks on nothing. `reason` is what
    /// the session needs done, in its own words, carried on the ask.
    pub async fn hand_off_document(
        self: &Arc<Self>,
        seat: &SessionSlot,
        path: &str,
        reviewable: bool,
        reason: &str,
    ) -> Result<(String, DocumentHandOffEnding), String> {
        // Captured before the read's await: a teardown while the read is in
        // flight bumps the seat's epoch, so the registration below refuses
        // rather than parking an ask no occupant will own.
        let epoch = self.document_handoff_epoch(seat);
        let read_seat = seat.clone();
        let path = path.to_owned();
        let workspace = Arc::clone(self);
        // The access snapshot (a git thread's worktree path can run git),
        // the ceiling and the resolve/read all touch config or disk; run
        // them on the blocking pool rather than the runtime thread.
        let resolved = tokio::task::spawn_blocking(move || {
            let access = workspace.document_access_for_session(&read_seat);
            let roots = access.admitted_roots();
            let documents_root = access.documents_root;
            let Some(cwd) = access.cwd else {
                return Err(format!("forge holds no session for {}", read_seat.display()));
            };
            let ceiling = workspace.document_max_bytes();
            crate::env::documents::read_with_documents_root(
                &cwd,
                &roots,
                documents_root.as_deref(),
                &path,
                reviewable,
                ceiling,
            )
            .map(|read| read.path.to_string_lossy().into_owned())
            .map_err(|refusal| refusal.to_string())
        })
        .await
        .map_err(|error| format!("reading the document failed: {error}"))??;
        // The ask carries what the AGENT asked for, not the document's own
        // reviewability: a reader can comment on any document a client can
        // read, so the flag is the hand-off's own fact and nothing gates on
        // the read's answer.
        let Some((id, ending)) =
            self.register_document_hand_off_at_epoch(seat, &resolved, reviewable, reason, epoch)
        else {
            return Err(format!(
                "the session {} ended while the document was being read; the hand-off was not \
                 offered",
                seat.display()
            ));
        };
        // A waiter that goes away releases the park. Resolving an id the
        // normal path already removed is a no-op, so the guard needs no
        // arming flag: it only ever fires on the drop.
        let _guard = AbandonOnDrop { workspace: self, id, seat };
        Ok((resolved, ending.await.unwrap_or(DocumentHandOffEnding::Abandoned)))
    }
}

/// Releases a parked hand-off as [`DocumentHandOffEnding::Abandoned`] when
/// the awaiting call goes away mid-ask - a cancelled turn must not leave the
/// registry holding a sender nothing awaits, or an ask no view can close.
struct AbandonOnDrop<'a> {
    workspace: &'a Workspace,
    id: uuid::Uuid,
    seat: &'a SessionSlot,
}

impl Drop for AbandonOnDrop<'_> {
    fn drop(&mut self) {
        self.workspace.resolve_document_hand_off(
            self.id,
            self.seat,
            DocumentHandOffEnding::Abandoned,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use forge_primitives::document::DocumentHandOffEnding;

    use crate::SessionSlot;
    use crate::workspace::Workspace;

    /// A workspace holding one project rooted at `cwd` with `roots` as
    /// its document roots, and the project's orchestrator slot. The project is
    /// declared in the config rather than seeded into the test overlay:
    /// an orchestrator's cwd comes from `project_for_slot`, which reads
    /// `config.projects`.
    fn ws_with_project(cwd: &str, roots: Vec<PathBuf>) -> (Arc<Workspace>, SessionSlot) {
        ws_with_project_in(PathBuf::from("/tmp/forge-document-roots-test"), cwd, roots)
    }

    /// [`ws_with_project`] over a caller-owned config directory, so the
    /// derived documents root lands under a tempdir.
    fn ws_with_project_in(
        cfg_dir: PathBuf,
        cwd: &str,
        roots: Vec<PathBuf>,
    ) -> (Arc<Workspace>, SessionSlot) {
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.projects.push(crate::config::LoadedProject {
            name: "myproj".to_owned(),
            path: PathBuf::from(cwd),
            project_key: forge_userdata::catalog::scan::project_key_for_directory(Some(cwd)),
            connector: None,
            display_path: cwd.to_owned(),
            org: "TestOrg".to_owned(),
            accounts: Vec::new(),
            fallback_accounts: Vec::new(),
            model: None,
            env: std::collections::HashMap::new(),
            env_file: None,
            max_threads: None,
            permission_mode: forge_primitives::permission::PermissionMode::Auto,
            document_roots: roots,
            handoff: None,
            browser_profile: forge_primitives::browser::ProfileKey::of("TestOrg", "default")
                .expect("a profile key"),
            slack_workspace: None,
            engine: forge_agent::client::EngineSetting::built_in(),
        });
        let (ws, _rx) =
            Workspace::testing_stub_with_config(cfg_dir, config).expect("the stub builds");
        (ws, SessionSlot::orchestrator("TestOrg", "myproj"))
    }

    /// **A waiter that goes away releases its park.** The document guard
    /// carries the same rule the browser and Slack ones do: a cancelled
    /// turn must not leave an ask no view can close.
    #[tokio::test]
    async fn a_hand_off_waiter_that_dies_is_reported_as_abandoned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonical");
        std::fs::create_dir_all(base.join("tree/docs")).expect("the tree");
        std::fs::write(base.join("tree/docs/readme.md"), b"# hi\n").expect("the document");
        let (ws, seat) = ws_with_project(&base.join("tree").to_string_lossy(), Vec::new());
        let mut updates = ws.subscribe_answerer();

        let task = tokio::spawn({
            let ws = Arc::clone(&ws);
            let seat = seat.clone();
            async move { ws.hand_off_document(&seat, "docs/readme.md", false, "read the readme").await }
        });
        // The ask lands in the registry, which is what the blocked call just
        // did.
        let mut pending = false;
        for _ in 0..400 {
            while let Ok(frame) = updates.try_recv() {
                if matches!(
                    &*frame.update,
                    crate::protocol::SessionUpdate::DocumentHandOffPending { .. }
                ) {
                    pending = true;
                }
            }
            if pending {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(pending, "the blocked call parked the ask");

        task.abort();
        let _ = task.await;

        let mut resolved = Vec::new();
        while let Ok(frame) = updates.try_recv() {
            if let crate::protocol::SessionUpdate::DocumentHandOffResolved { ending, .. } =
                &*frame.update
            {
                resolved.push(ending.clone());
            }
        }
        assert_eq!(
            resolved,
            vec![DocumentHandOffEnding::Abandoned],
            "a dropped waiter says which ending took the ask",
        );
        assert!(ws.document_handoffs.lock().parked.is_empty(), "and leaves nothing registered");
    }

    /// The hand-off consults the seat's PROJECT's document_roots: a file
    /// under one gets past the containment check and parks with no client
    /// attached, while the same call on a project declaring none is the
    /// outside-the-tree sentence - the control that the roots are what
    /// carried it.
    #[tokio::test]
    async fn the_hand_off_reads_through_the_seats_projects_document_roots() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonical");
        let tree = base.join("tree");
        std::fs::create_dir_all(&tree).expect("the session tree");
        std::fs::create_dir_all(base.join("vault")).expect("the vault");
        std::fs::write(base.join("vault/plan.md"), b"# plan\n").expect("the vault document");
        let plan = base.join("vault/plan.md").to_string_lossy().into_owned();

        let (ws, seat) = ws_with_project(&tree.to_string_lossy(), vec![base.join("vault")]);
        let handed = {
            let ws = Arc::clone(&ws);
            let seat = seat.clone();
            let plan = plan.clone();
            tokio::spawn(
                async move { ws.hand_off_document(&seat, &plan, false, "read the plan").await },
            )
        };
        let mut parked = false;
        for _ in 0..400 {
            if !ws.document_handoffs.lock().parked.is_empty() {
                parked = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(parked, "the read got past containment and the hand-off parked");
        let parked_ask = ws.pending_asks(&seat).into_iter().find_map(|ask| match ask {
            crate::protocol::PendingAsk::DocumentHandOff(held) => Some(*held),
            _ => None,
        });
        assert_eq!(
            parked_ask.as_ref().map(|ask| ask.path.as_str()),
            Some(plan.as_str()),
            "a configured-root hand-off keeps resolving the absolute path as given",
        );
        assert_eq!(
            parked_ask.as_ref().map(|ask| ask.reason.as_str()),
            Some("read the plan"),
            "and carries the session's reason through the pending ask read",
        );
        handed.abort();
        let _ = handed.await;

        let (no_roots, no_roots_seat) = ws_with_project(&tree.to_string_lossy(), Vec::new());
        let refusal = no_roots
            .hand_off_document(&no_roots_seat, &plan, false, "read the plan")
            .await
            .expect_err("outside the tree and every root");
        assert!(
            refusal.contains("resolves outside the session's tree"),
            "the control is the refusal sentence: {refusal}"
        );
    }

    /// A relative path handed off from a seat resolves under the derived
    /// documents directory when the session tree does not hold it, and the
    /// parked ask carries the resolved absolute path.
    #[tokio::test]
    async fn a_relative_hand_off_resolves_under_the_seats_documents_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonical");
        let tree = base.join("tree");
        std::fs::create_dir_all(&tree).expect("the session tree");
        let cfg_dir = base.join("cfg");
        let (ws, seat) = ws_with_project_in(cfg_dir, &tree.to_string_lossy(), Vec::new());
        let documents_root = ws.documents_root_for_session(&seat).expect("derived root");
        std::fs::create_dir_all(documents_root.join("specs")).expect("specs dir");
        std::fs::write(documents_root.join("specs/2026-12-20-x.html"), b"<!doctype html><p>x</p>")
            .expect("the document");
        let expected =
            documents_root.canonicalize().expect("canonical").join("specs/2026-12-20-x.html");

        let handed = {
            let ws = Arc::clone(&ws);
            let seat = seat.clone();
            tokio::spawn(async move {
                ws.hand_off_document(&seat, "specs/2026-12-20-x.html", true, "approve the spec")
                    .await
            })
        };
        let mut parked = None;
        for _ in 0..400 {
            parked = ws.pending_asks(&seat).into_iter().find_map(|ask| match ask {
                crate::protocol::PendingAsk::DocumentHandOff(held) => Some(*held),
                _ => None,
            });
            if parked.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let ask = parked.expect("the hand-off parked");
        assert_eq!(
            ask.path,
            expected.to_string_lossy(),
            "the ask carries the resolved absolute path under the documents directory",
        );
        assert!(ask.reviewable, "and the hand-off's own reviewable flag");
        assert_eq!(ask.reason, "approve the spec", "and the session's own reason");
        handed.abort();
        let _ = handed.await;
    }

    /// A relative path that `..`-walks out of the derived documents
    /// directory is refused with the outside-tree sentence naming the path
    /// as given, and parks nothing.
    #[tokio::test]
    async fn a_relative_hand_off_escaping_the_documents_root_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonical");
        let tree = base.join("tree");
        std::fs::create_dir_all(&tree).expect("the session tree");
        let cfg_dir = base.join("cfg");
        let (ws, seat) = ws_with_project_in(cfg_dir, &tree.to_string_lossy(), Vec::new());
        let documents_root = ws.documents_root_for_session(&seat).expect("derived root");
        std::fs::create_dir_all(&documents_root).expect("documents root");
        std::fs::write(
            documents_root.parent().expect("projects key dir").join("escape.html"),
            b"<p>secret</p>",
        )
        .expect("the escaped document");

        let refusal = ws
            .hand_off_document(&seat, "../escape.html", false, "read the escape")
            .await
            .expect_err("the escape is refused");
        assert!(
            refusal.contains("resolves outside the session's tree"),
            "the existing outside-tree sentence: {refusal}",
        );
        assert!(refusal.contains("../escape.html"), "naming the path as given: {refusal}");
        assert!(ws.document_handoffs.lock().parked.is_empty(), "and nothing parks");
    }

    /// A hand-off that captured its seat's epoch before awaiting its read
    /// and finds the seat's asks abandoned meanwhile (a teardown sweep during
    /// the read) refuses at registration and parks nothing, so no later
    /// occupant inherits an ask it never raised.
    #[tokio::test]
    async fn a_hand_off_abandoned_during_the_read_registers_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonical");
        std::fs::create_dir_all(base.join("tree")).expect("the tree");
        let (ws, seat) = ws_with_project(&base.join("tree").to_string_lossy(), Vec::new());

        let epoch = ws.document_handoff_epoch(&seat);
        // The teardown sweep that can land while the read is in flight.
        ws.abandon_document_handoffs(&seat);
        let refused = ws.register_document_hand_off_at_epoch(
            &seat,
            "docs/readme.md",
            false,
            "read the readme",
            epoch,
        );
        assert!(refused.is_none(), "the epoch moved, so registration refuses the stale hand-off");
        assert!(ws.document_handoffs.lock().parked.is_empty(), "and parks nothing");
        assert!(ws.pending_asks(&seat).is_empty(), "no ask is raised for the gone seat");
    }

    /// The control: when the seat's epoch has not moved, a hand-off
    /// registers against its captured epoch, parks, and resolves normally.
    #[tokio::test]
    async fn a_hand_off_registers_when_the_seat_epoch_is_unchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonical");
        std::fs::create_dir_all(base.join("tree/docs")).expect("the tree");
        std::fs::write(base.join("tree/docs/readme.md"), b"# hi\n").expect("the document");
        let (ws, seat) = ws_with_project(&base.join("tree").to_string_lossy(), Vec::new());

        let epoch = ws.document_handoff_epoch(&seat);
        let (id, ending) = ws
            .register_document_hand_off_at_epoch(
                &seat,
                "docs/readme.md",
                true,
                "approve the readme",
                epoch,
            )
            .expect("an unchanged epoch registers");
        assert_eq!(
            ws.pending_asks(&seat)
                .into_iter()
                .filter_map(|ask| match ask {
                    crate::protocol::PendingAsk::DocumentHandOff(held) => Some(held.id),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            vec![id],
            "the hand-off parked on the seat",
        );
        let parked = ws.pending_asks(&seat).into_iter().find_map(|ask| match ask {
            crate::protocol::PendingAsk::DocumentHandOff(held) => Some(*held),
            _ => None,
        });
        assert_eq!(
            parked.map(|ask| ask.reason),
            Some("approve the readme".to_owned()),
            "the pending ask read carries the reason",
        );
        assert!(ws.resolve_document_hand_off(
            id,
            &seat,
            DocumentHandOffEnding::Approve { review_id: None, note: None },
        ));
        assert_eq!(
            ending.await.expect("the waiter is answered"),
            DocumentHandOffEnding::Approve { review_id: None, note: None },
        );
        assert!(ws.document_handoffs.lock().parked.is_empty(), "and the park released");
    }
}
