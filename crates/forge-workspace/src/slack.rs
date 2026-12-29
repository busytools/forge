//! The workspace's half of the Slack subsystem's seams.
//!
//! The subsystem owns its state: the clients, the subscription set each pump
//! sweeps, the durable cursors and followed threads, the held drafts and the
//! pumps' own life. The workspace owns what every host owns - the redb store,
//! the update fanout, the ask sequence, the project catalogue and the
//! delivery path into a session - and the two meet here.
//!
//! [`SlackPorts`] implements [`SlackStore`], [`SlackEmit`] and [`AskSink`];
//! [`build`] assembles the handle the boot path and the facade keep. Nothing
//! in this module holds the subsystem's state: `slack` is a handle, and the
//! subsystem reads the workspace only through the seams.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use forge_primitives::slack::{
    SlackMessage, SlackSubscription, SlackThreadOwner, SlackThreadRecord, ThreadAnchorClass,
    ThreadAnchorRewrite, ThreadRowDrop,
};
use forge_primitives::{AskSink, PendingInteractionKind, SessionSlot};
use forge_tools::slack::{Slack, SlackEmit, SlackSeams, SlackStore, SlackUpdate, SlackWorkspaces};
use parking_lot::Mutex;
use uuid::Uuid;

use crate::protocol::SessionUpdate;
use crate::target::ProjectKey;
use crate::update_fanout::UpdateFanout;
use crate::workspace::Workspace;

/// The subsystem's seams over this workspace: the durable store, the wire
/// frames, the ask numbering and the two host actions that are not a frame.
pub(crate) struct SlackPorts {
    db: Arc<Mutex<Option<crate::store::Db>>>,
    updates: UpdateFanout,
    pending_seq: Arc<Mutex<HashMap<SessionSlot, u64>>>,
    /// Set once the workspace exists as an `Arc`: the announcement reads the
    /// project catalogue and the sibling connector's set, and a delivery
    /// enters a session's task, so neither can be answered from a store
    /// handle alone.
    workspace: std::sync::OnceLock<std::sync::Weak<Workspace>>,
}

impl SlackPorts {
    pub(crate) fn new(
        db: Arc<Mutex<Option<crate::store::Db>>>,
        updates: UpdateFanout,
        pending_seq: Arc<Mutex<HashMap<SessionSlot, u64>>>,
    ) -> Self {
        Self { db, updates, pending_seq, workspace: std::sync::OnceLock::new() }
    }

    /// Bind the two host actions that need the workspace itself. Called from
    /// every `Arc<Workspace>` entry the Slack subsystem can be reached
    /// through; setting it twice is a no-op.
    pub(crate) fn bind(&self, workspace: &Arc<Workspace>) {
        let _ = self.workspace.set(Arc::downgrade(workspace));
    }

    fn host(&self) -> Option<Arc<Workspace>> {
        self.workspace.get()?.upgrade()
    }
}

/// A one-shot pause the anchor rewrite runs between two rows, armed only by
/// the rewrite race test. It runs with no store guard held, so the closure
/// may write (a follow racing the rewrite) and prove the rewrite's per-row
/// re-read keeps what it wrote. The argument is the row the pass just
/// finished, so the test can race the row still ahead of it whatever order
/// the store lists keys in.
#[cfg(any(test, feature = "testing"))]
type RewriteRowPause = parking_lot::Mutex<Option<Box<dyn FnOnce(&str) + Send>>>;

#[cfg(any(test, feature = "testing"))]
static REWRITE_ROW_PAUSE: std::sync::OnceLock<RewriteRowPause> = std::sync::OnceLock::new();

#[cfg(any(test, feature = "testing"))]
fn rewrite_row_pause() -> &'static RewriteRowPause {
    REWRITE_ROW_PAUSE.get_or_init(|| parking_lot::Mutex::new(None))
}

/// Arm a pause the rewrite runs once between two rows; the closure is told
/// the row the pass just finished and may write to the store. Fixtures only.
#[cfg(test)]
pub(crate) fn pause_rewrite_between_rows_for_test(pause: impl FnOnce(&str) + Send + 'static) {
    *rewrite_row_pause().lock() = Some(Box::new(pause));
}

#[cfg(any(test, feature = "testing"))]
fn run_rewrite_row_pause(parent_ts: &str) {
    if let Some(pause) = rewrite_row_pause().lock().take() {
        pause(parent_ts);
    }
}

/// The row (1-based, in listing order) whose update fails during the next
/// anchor rewrite, armed only by the mid-pass failure test.
#[cfg(any(test, feature = "testing"))]
static REWRITE_ROW_FAILURE: std::sync::OnceLock<parking_lot::Mutex<Option<usize>>> =
    std::sync::OnceLock::new();

#[cfg(any(test, feature = "testing"))]
fn rewrite_row_failure() -> &'static parking_lot::Mutex<Option<usize>> {
    REWRITE_ROW_FAILURE.get_or_init(|| parking_lot::Mutex::new(None))
}

/// Arm the rewrite to fail at the Nth row it visits; the removals already
/// made come back with the error. Fixtures only.
#[cfg(test)]
pub(crate) fn fail_rewrite_row_at_for_test(row: usize) {
    *rewrite_row_failure().lock() = Some(row);
}

#[cfg(any(test, feature = "testing"))]
fn take_rewrite_row_failure(row: usize) -> bool {
    let mut armed = rewrite_row_failure().lock();
    if *armed == Some(row) {
        *armed = None;
        return true;
    }
    false
}

impl SlackStore for SlackPorts {
    fn available(&self) -> bool {
        self.db.lock().is_some()
    }

    fn insert_subscription(&self, subscription: &SlackSubscription) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::insert(db, subscription).map_err(|error| error.to_string())
    }

    fn list_subscriptions(&self) -> Result<Vec<SlackSubscription>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(Vec::new()) };
        crate::store::slack::list(db).map_err(|error| error.to_string())
    }

    fn remove_subscription(&self, id: Uuid) -> Result<bool, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(false) };
        crate::store::slack::remove(db, id).map_err(|error| error.to_string())
    }

    fn update_subscription(
        &self,
        id: Uuid,
        update: &mut dyn FnMut(&mut SlackSubscription),
    ) -> Result<bool, String> {
        // **The guard spans the read and the write**, like `update_thread`:
        // a heal that read the durable set before an unsubscribe and wrote
        // after it would recreate the row the removal just took.
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(false) };
        let mut stored = crate::store::slack::list(db).map_err(|error| error.to_string())?;
        let Some(subscription) = stored.iter_mut().find(|sub| sub.id == id) else {
            return Ok(false);
        };
        update(subscription);
        crate::store::slack::insert(db, subscription).map_err(|error| error.to_string())?;
        Ok(true)
    }

    fn watermark(&self, workspace: &str, conversation: &str) -> Result<Option<String>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(None) };
        crate::store::slack::watermark(db, workspace, conversation)
            .map_err(|error| error.to_string())
    }

    fn set_watermark(&self, workspace: &str, conversation: &str, ts: &str) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::set_watermark(db, workspace, conversation, ts)
            .map_err(|error| error.to_string())
    }

    fn remove_watermark(&self, workspace: &str, conversation: &str) -> Result<bool, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(false) };
        crate::store::slack::remove_watermark(db, workspace, conversation)
            .map_err(|error| error.to_string())
    }

    fn watermark_conversations(&self, workspace: &str) -> Result<Vec<String>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(Vec::new()) };
        crate::store::slack::watermark_conversations(db, workspace)
            .map_err(|error| error.to_string())
    }

    fn thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<SlackThreadRecord>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(None) };
        crate::store::slack::thread(db, workspace, conversation, parent_ts)
            .map_err(|error| error.to_string())
    }

    fn set_thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        record: &SlackThreadRecord,
    ) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::set_thread(db, workspace, conversation, parent_ts, record)
            .map_err(|error| error.to_string())
    }

    fn update_thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        update: &mut dyn FnMut(&mut Option<SlackThreadRecord>),
    ) -> Result<(Option<SlackThreadRecord>, bool), String> {
        // **The guard spans the read and the write.** The subsystem's other
        // store calls lock per call; a thread's read-modify-write must not,
        // or a prune can read before a delivery's write and drop the owner it
        // added.
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok((None, false)) };
        let before = crate::store::slack::thread(db, workspace, conversation, parent_ts)
            .map_err(|error| error.to_string())?;
        let mut record = before.clone();
        update(&mut record);
        // **An unchanged row is not written.** Every write is a redb commit
        // and an fsync on the async executor; the probe re-follows its
        // newest page every minute, and without this each of those paid a
        // commit for a row that already held the owner.
        if record == before {
            return Ok((record, false));
        }
        if let Some(record) = record {
            crate::store::slack::set_thread(db, workspace, conversation, parent_ts, &record)
                .map_err(|error| error.to_string())?;
            Ok((Some(record), true))
        } else {
            crate::store::slack::remove_thread(db, workspace, conversation, parent_ts)
                .map_err(|error| error.to_string())?;
            Ok((None, true))
        }
    }

    fn threads_for(
        &self,
        workspace: &str,
        conversation: &str,
    ) -> Result<Vec<(String, SlackThreadRecord)>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(Vec::new()) };
        crate::store::slack::threads_for(db, workspace, conversation)
            .map_err(|error| error.to_string())
    }

    fn threads_for_workspace(
        &self,
        workspace: &str,
    ) -> Result<Vec<(String, String, SlackThreadRecord)>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(Vec::new()) };
        crate::store::slack::threads_for_workspace(db, workspace).map_err(|error| error.to_string())
    }

    /// **The listing is only the set of keys; each row's read and write run
    /// inside one guarded update.** A follow that lands after the listing
    /// but before its row is visited is preserved: the update re-reads the
    /// row under the store's one guard, so nothing a concurrent write added
    /// is overwritten from a stale copy. The guard is the store's, not the
    /// row's - a writer waits for one row's read-modify-write, not the
    /// whole pass, which is the shape the old whole-pass lock lacked. The
    /// removals come back for the caller's drop contract: the row's clocks,
    /// a resume mark naming its conversation, and a participating row's
    /// loss line.
    ///
    /// **A removal is final when its row's update lands.** The rows already
    /// deleted come back beside a mid-pass error rather than with it: the
    /// caller settles every removed row whatever stopped the pass.
    fn rewrite_thread_anchors(
        &self,
        workspace: &str,
        subscription: Uuid,
        from: Option<ThreadAnchorClass>,
        to: Option<ThreadAnchorClass>,
    ) -> ThreadAnchorRewrite {
        let keys: Vec<(String, String)> = {
            let db = self.db.lock();
            let Some(db) = db.as_ref() else { return ThreadAnchorRewrite::default() };
            match crate::store::slack::threads_for_workspace(db, workspace) {
                Ok(rows) => rows
                    .into_iter()
                    .map(|(conversation, parent_ts, _record)| (conversation, parent_ts))
                    .collect(),
                Err(error) => {
                    return ThreadAnchorRewrite {
                        removed: Vec::new(),
                        error: Some(error.to_string()),
                    };
                }
            }
        };
        #[cfg(any(test, feature = "testing"))]
        let mut visited = 0usize;
        let mut removed = Vec::new();
        let mut error = None;
        for (conversation, parent_ts) in keys {
            #[cfg(any(test, feature = "testing"))]
            {
                visited += 1;
                if take_rewrite_row_failure(visited) {
                    error = Some("the thread write failed".to_owned());
                    break;
                }
            }
            let mut dropped: Option<ThreadRowDrop> = None;
            let mut update = |record: &mut Option<SlackThreadRecord>| {
                let Some(existing) = record.as_mut() else { return };
                let before = existing.clone();
                existing.rewrite_anchors(subscription, from, to);
                if *existing == before {
                    return;
                }
                if existing.owners.is_empty() && existing.participants.is_empty() {
                    dropped = Some(ThreadRowDrop {
                        conversation: conversation.clone(),
                        parent_ts: parent_ts.clone(),
                        generation: existing.generation,
                        cursor: existing.cursor.clone(),
                        participating: existing.participating,
                    });
                    *record = None;
                }
            };
            match self.update_thread(workspace, &conversation, &parent_ts, &mut update) {
                Ok(_) => {}
                Err(stop) => {
                    error = Some(stop);
                    break;
                }
            }
            if let Some(drop) = dropped {
                removed.push(drop);
            }
            #[cfg(any(test, feature = "testing"))]
            run_rewrite_row_pause(&parent_ts);
        }
        ThreadAnchorRewrite { removed, error }
    }

    fn remove_thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<bool, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(false) };
        crate::store::slack::remove_thread(db, workspace, conversation, parent_ts)
            .map_err(|error| error.to_string())
    }

    fn thread_delivery(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
    ) -> Result<Option<String>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(None) };
        crate::store::slack::thread_delivery(db, workspace, conversation, parent_ts, owner)
            .map_err(|error| error.to_string())
    }

    fn set_thread_delivery(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
        ts: &str,
        generation: u64,
    ) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::set_thread_delivery(
            db,
            workspace,
            conversation,
            parent_ts,
            owner,
            ts,
            generation,
        )
        .map(|_wrote| ())
        .map_err(|error| error.to_string())
    }

    fn mention_delivered(&self, workspace: &str) -> Result<Vec<(String, String)>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(Vec::new()) };
        crate::store::slack::mention_delivered(db, workspace).map_err(|error| error.to_string())
    }

    fn mark_mentions_delivered(
        &self,
        workspace: &str,
        hits: &[(String, String)],
    ) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::mark_mentions_delivered(db, workspace, hits)
            .map_err(|error| error.to_string())
    }

    fn sweep_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(None) };
        crate::store::slack::sweep_resume(db, workspace, scope).map_err(|error| error.to_string())
    }

    fn set_sweep_resume(
        &self,
        workspace: &str,
        scope: &str,
        conversation: Option<&str>,
    ) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::set_sweep_resume(db, workspace, scope, conversation)
            .map_err(|error| error.to_string())
    }

    fn thread_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(None) };
        crate::store::slack::thread_resume(db, workspace, scope).map_err(|error| error.to_string())
    }

    fn set_thread_resume(
        &self,
        workspace: &str,
        scope: &str,
        position: Option<&str>,
    ) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::set_thread_resume(db, workspace, scope, position)
            .map_err(|error| error.to_string())
    }

    fn clear_thread_resume_if_names(
        &self,
        workspace: &str,
        scope: &str,
        conversation: &str,
    ) -> Result<bool, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(false) };
        crate::store::slack::clear_thread_resume_if_names(db, workspace, scope, conversation)
            .map_err(|error| error.to_string())
    }

    fn sweep_instant(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(None) };
        crate::store::slack::sweep_instant(db, workspace, scope).map_err(|error| error.to_string())
    }

    fn set_sweep_instant(&self, workspace: &str, scope: &str, instant: &str) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::set_sweep_instant(db, workspace, scope, instant)
            .map_err(|error| error.to_string())
    }

    fn history_resume(
        &self,
        workspace: &str,
        conversation: &str,
    ) -> Result<Option<String>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(None) };
        crate::store::slack::history_resume(db, workspace, conversation)
            .map_err(|error| error.to_string())
    }

    fn set_history_resume(
        &self,
        workspace: &str,
        conversation: &str,
        cursor: Option<&str>,
    ) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::set_history_resume(db, workspace, conversation, cursor)
            .map_err(|error| error.to_string())
    }

    fn reply_resume(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<String>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(None) };
        crate::store::slack::reply_resume(db, workspace, conversation, parent_ts)
            .map_err(|error| error.to_string())
    }

    fn set_reply_resume(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        cursor: Option<&str>,
        generation: u64,
    ) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::set_reply_resume(
            db,
            workspace,
            conversation,
            parent_ts,
            cursor,
            generation,
        )
        .map(|_wrote| ())
        .map_err(|error| error.to_string())
    }

    fn own_post_by(
        &self,
        workspace: &str,
        conversation: &str,
        ts: &str,
        owner: Option<&SlackThreadOwner>,
    ) -> Result<bool, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(false) };
        crate::store::slack::own_post_by(db, workspace, conversation, ts, owner)
            .map_err(|error| error.to_string())
    }

    fn own_post_any(&self, workspace: &str, conversation: &str, ts: &str) -> Result<bool, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(false) };
        crate::store::slack::own_post_any(db, workspace, conversation, ts)
            .map_err(|error| error.to_string())
    }

    fn record_own_post(
        &self,
        workspace: &str,
        conversation: &str,
        ts: &str,
        now: u64,
        owner: Option<&SlackThreadOwner>,
    ) -> Result<(), String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return Ok(()) };
        crate::store::slack::record_own_post(db, workspace, conversation, ts, now, owner)
            .map_err(|error| error.to_string())
    }
}

impl SlackEmit for SlackPorts {
    fn emit(&self, update: SlackUpdate) -> bool {
        match update {
            // The answering send reports whether a dock took the card; the
            // draft parks either way, so the report ends nothing.
            SlackUpdate::PostPending { key, draft } => {
                self.updates.send_answering(SessionUpdate::SlackPostPending { key, draft })
            }
            SlackUpdate::DraftResolved { key, id, ending } => {
                self.updates.send(SessionUpdate::SlackDraftResolved { key, id, ending })
            }
        }
    }

    fn subscriptions_changed(&self, project: &str) {
        // `ConnectorSubscriptionsChanged` carries both connectors' sets -
        // the section a client patches is one - so the workspace composes it
        // rather than the subsystem knowing gotify exists.
        let Some(workspace) = self.host() else {
            tracing::debug!(
                target: "forge_workspace::slack",
                event_name = "slack_announce_unbound",
                project,
                "no workspace is bound yet; a subscription announcement was dropped",
            );
            return;
        };
        workspace.announce_connector_subscriptions_changed(project);
    }

    fn deliver(
        &self,
        project: &str,
        team_role: Option<&str>,
        messages: &[SlackMessage],
        class: forge_tools::slack::DeliveryClass,
        corrections: &[forge_tools::slack::SlackEditCorrection],
    ) -> forge_tools::slack::SlackDelivery {
        let Some(workspace) = self.host() else {
            tracing::debug!(
                target: "forge_workspace::slack",
                event_name = "slack_deliver_unbound",
                project,
                messages = messages.len(),
                "no workspace is bound yet; a delivered batch was refused",
            );
            return forge_tools::slack::SlackDelivery::Failed;
        };
        // Direct, not via the command bus: the pump needs the delivery's
        // own outcome, and a bus round-trip reports only that the command
        // was accepted - a mid-delivery failure would read as success and
        // advance the cursor past an undelivered message.
        crate::spawn::deliver_slack_block_with_corrections(
            &workspace,
            project,
            team_role,
            messages.to_vec(),
            class,
            corrections,
        )
    }
}

impl AskSink for SlackPorts {
    fn note(&self, seat: &SessionSlot, _kind: PendingInteractionKind) {
        // The one counter the workspace's own registries bump too: the number
        // is the ask's identity on the wire.
        crate::workspace::note_ask_in(&self.pending_seq, seat);
    }

    fn resolve(&self, _seat: &SessionSlot, _id: Uuid) {
        // **The source's own read clears the mark.** A settled draft leaves
        // the registry, and `AskSource::held` is what the needs-you read
        // walks, so there is no per-ask state here to clear.
    }
}

/// Assemble the subsystem and its ports. The HTTP factory is the workspace's
/// because the extra TLS roots are `forge-env`'s, which the tool crate may
/// not depend on; every other seam is a field on the ports.
pub(crate) fn build(
    clients: Arc<SlackWorkspaces>,
    configs: Vec<forge_primitives::slack::SlackConfig>,
    subscriptions: Vec<SlackSubscription>,
    load_failed: bool,
    db: Arc<Mutex<Option<crate::store::Db>>>,
    updates: UpdateFanout,
    pending_seq: Arc<Mutex<HashMap<SessionSlot, u64>>>,
) -> (Arc<Slack>, Arc<SlackPorts>) {
    let ports = Arc::new(SlackPorts::new(db, updates, pending_seq));
    let http: Arc<forge_tools::slack::PumpHttp> = Arc::new(|timeout| {
        forge_env::http_trust::with_extra_roots(reqwest::Client::builder().timeout(timeout))
            .build()
            .map_err(|error| error.to_string())
    });
    let slack = Arc::new(Slack::new(
        clients,
        configs,
        subscriptions,
        load_failed,
        SlackSeams {
            store: Arc::clone(&ports) as Arc<dyn SlackStore>,
            emit: Arc::clone(&ports) as Arc<dyn SlackEmit>,
            sink: Arc::clone(&ports) as Arc<dyn AskSink>,
            http,
        },
    ));
    (slack, ports)
}

impl forge_tools::slack::facade::SlackFacadeHost for Workspace {
    fn slack_workspace(&self, caller: &SessionSlot) -> Option<String> {
        self.slack_workspace_for_slot(caller)
    }

    fn caller(&self, caller: &SessionSlot) -> Option<forge_tools::slack::facade::SlackCaller> {
        let cx = crate::mcp::caller_context::caller_context(self, caller)?;
        Some(forge_tools::slack::facade::SlackCaller {
            project_name: cx.project_name,
            worker_label: cx.thread_label,
        })
    }

    fn identity(&self, caller: &SessionSlot) -> Option<(String, Option<String>, bool)> {
        // The same owner shape gotify records, because a connector
        // subscription's owner is one concept.
        crate::mcp::caller_context::resolve_identity(self, caller)
    }
}

impl Workspace {
    /// Bind the subsystem's host callbacks to this workspace. Idempotent.
    pub(crate) fn bind_slack(self: &Arc<Self>) {
        self.slack_ports.bind(self);
    }

    /// The Slack family's tool provider for one session: the facade over the
    /// subsystem handle and this workspace as its host, both weak so the host
    /// tool catalogue the workspace owns cannot keep it alive.
    pub(crate) fn slack_tools(
        self: &Arc<Self>,
        slot: SessionSlot,
    ) -> Arc<dyn forge_tools::native::host::HostToolProvider> {
        // No bind here: boot's Slack start calls bind before the cron
        // catch-up can spawn a session (whose host tool catalogue composes
        // this provider), and `testing_stub` binds at construction. An unbound
        // arm is the debug record of a host that reached this without
        // either, not a state a tool call can create.
        let host: Arc<dyn forge_tools::slack::facade::SlackFacadeHost> = self.clone();
        let facade: Arc<dyn forge_tools::slack::facade::SlackFacade> =
            Arc::new(forge_tools::slack::facade::ProdSlackFacade::new(
                Arc::downgrade(&self.slack),
                Arc::downgrade(&host),
            ));
        Arc::new(forge_tools::slack::SlackTools::new(facade, slot))
    }

    /// Prove each configured `[[slack]]` token once. The host action that
    /// needs the workspace, so this is also where the binding lands before
    /// any subscribe can announce.
    pub fn start_slack_verification(self: &Arc<Self>) {
        self.bind_slack();
        self.slack.start_slack_verification();
    }

    /// Start one pump per configured workspace that has a subscription.
    pub fn start_slack_subsystem(self: &Arc<Self>) {
        self.bind_slack();
        self.slack.start_slack_subsystem();
    }

    /// Stop the pumps whose workspace no longer has a subscription.
    pub fn stop_slack_subsystem_if_idle(&self) {
        self.slack.stop_slack_subsystem_if_idle();
    }

    /// Per-workspace pump liveness, for the Inspector's SLACK section.
    pub fn slack_connected_workspaces(&self) -> BTreeMap<String, bool> {
        self.slack.slack_connected_workspaces()
    }

    /// Every Slack subscription owned in `project`, for the connectors
    /// surface's Slack section.
    pub fn slack_subscriptions_for_project(
        &self,
        project: &str,
    ) -> Vec<forge_primitives::slack::SlackSubscription> {
        self.slack.slack_subscriptions_for_project(project)
    }

    /// Whether boot could not read the durable Slack subscriptions.
    pub fn slack_subscription_load_failed(&self) -> bool {
        self.slack.slack_subscription_load_failed()
    }

    /// Remove every Slack subscription the thread `label` owns in the project
    /// `project_key` names. The project key is the workspace's catalogue; the
    /// subscription set is the subsystem's.
    pub(crate) fn remove_slack_subscriptions_for_thread(
        &self,
        project_key: &ProjectKey,
        label: &str,
    ) {
        let Some(project_name) = self
            .list_projects()
            .into_iter()
            .find(|view| view.key == *project_key)
            .map(|view| view.name)
        else {
            tracing::warn!(
                target: "forge_workspace::slack",
                project = %project_key.as_str(),
                label,
                "could not resolve a project name at thread teardown; its Slack subscriptions may be stranded",
            );
            return;
        };
        self.slack.remove_slack_subscriptions_for_worker(&project_name, label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use forge_primitives::slack::{
        SlackConfig, SlackDraft, SlackDraftAnswer, SlackDraftEnding, SlackSubscriptionTarget,
        SlackWatchMode, ThreadOwnerAnchor,
    };
    use forge_tools::slack::{DraftResolution, SlackHost as _, SlackUpdate};

    fn cfg(workspace: &str, token: &str) -> SlackConfig {
        SlackConfig {
            workspace: workspace.to_owned(),
            token: token.to_owned(),
            app_token: None,
            poll_seconds: 30,
            dm_poll_seconds: 150,
            thread_idle_days: 14,
            stale_after_hours: 24,
        }
    }

    fn sub_for(project: &str, team_role: Option<&str>) -> SlackSubscription {
        SlackSubscription {
            id: Uuid::new_v4(),
            workspace: "acme".to_owned(),
            project: project.to_owned(),
            team_role: team_role.map(str::to_owned),
            target: SlackSubscriptionTarget::DirectMessages,
            created_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    fn sub_for_conversation(project: &str, team_role: Option<&str>, id: &str) -> SlackSubscription {
        let mut sub = sub_for(project, team_role);
        sub.target = SlackSubscriptionTarget::Conversation {
            id: id.to_owned(),
            name: None,
            mode: SlackWatchMode::All,
        };
        sub
    }

    /// A workspace whose `[[slack]]` holds exactly `label`. The tempdir
    /// is returned so it outlives the workspace it names.
    fn workspace_with_one_slack_workspace(
        label: &str,
    ) -> (Arc<Workspace>, tempfile::TempDir, tokio::sync::mpsc::UnboundedReceiver<crate::SeatUpdate>)
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.slack = vec![cfg(label, "xoxp-test")];
        let (ws, rx) = Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
            .expect("the stub config's [[slack]] entries are well-formed");
        (ws, dir, rx)
    }

    fn answered(approved: bool) -> DraftResolution {
        DraftResolution::Answered(if approved {
            SlackDraftAnswer::Approve
        } else {
            SlackDraftAnswer::Decline
        })
    }

    fn draft(workspace: &str, conversation: &str) -> SlackDraft {
        SlackDraft {
            id: Uuid::new_v4(),
            workspace: workspace.to_owned(),
            conversation: conversation.to_owned(),
            conversation_label: conversation.to_owned(),
            thread_ts: None,
            text: "hello".to_owned(),
            operation: forge_primitives::slack::SlackDraftOperation::Post,
            thread: None,
            tagged: Vec::new(),
        }
    }

    /// One delivered message, saying what the test needs it to say.
    fn message_saying(conversation: &str, ts: &str, text: &str) -> SlackMessage {
        SlackMessage {
            workspace: "acme".to_owned(),
            conversation: conversation.to_owned(),
            conversation_label: conversation.to_owned(),
            ts: ts.to_owned(),
            thread_ts: None,
            user: Some("U9".to_owned()),
            author: None,
            text: text.to_owned(),
            parent_user_id: None,
            latest_reply: None,
            edited: None,
            files: Vec::new(),
            deleted: false,
            reaction: None,
        }
    }

    /// Through `Workspace::dispatch`, the route a view's dock answer takes:
    /// the registry the subsystem owns is reached through the handle.
    #[tokio::test]
    async fn the_dock_answer_reaches_the_registry_through_dispatch() {
        let (ws, _dir, _rx) = workspace_with_one_slack_workspace("acme");
        let caller = SessionSlot::thread("TestOrg", "forge", "caller");
        let (id, decision) = ws.slack.register_slack_draft(&caller, draft("acme", "C1"));

        ws.dispatch(crate::protocol::Command::RespondSlackPost {
            key: caller.clone(),
            id,
            answer: SlackDraftAnswer::Approve,
        })
        .expect("the dock answer routes to the workspace");

        assert_eq!(
            decision.await.expect("the held draft answers"),
            SlackDraftAnswer::Approve,
            "the answer the dock gave reaches the awaiting caller",
        );
    }

    /// A click on a dock the core has already resolved is refused with the
    /// reason, rather than dropped: the reader learns why the click did
    /// nothing.
    #[tokio::test]
    async fn a_stale_dock_answer_is_refused_with_the_reason() {
        let (ws, _dir, _rx) = workspace_with_one_slack_workspace("acme");
        let caller = SessionSlot::thread("TestOrg", "forge", "caller");
        let (id, _decision) = ws.slack.register_slack_draft(&caller, draft("acme", "C1"));
        assert!(ws.slack.resolve_slack_draft(id, &caller, answered(true)), "the draft was waiting");

        let refused = ws.dispatch(crate::protocol::Command::RespondSlackPost {
            key: caller,
            id,
            answer: SlackDraftAnswer::Approve,
        });

        assert!(
            matches!(refused, Err(crate::protocol::DispatchError::NoDraftWaiting { .. })),
            "a stale dock must report why the answer did not land: {refused:?}",
        );
    }

    /// The guard's owner half: a draft is answered by the session it was
    /// addressed to, so another session's dispatch is refused rather than
    /// reporting an answer that never landed.
    #[tokio::test]
    async fn another_session_answering_through_dispatch_is_refused() {
        let (ws, _dir, _rx) = workspace_with_one_slack_workspace("acme");
        let asker = SessionSlot::thread("TestOrg", "forge", "thread");
        let other = SessionSlot::orchestrator("TestOrg", "forge");
        let (id, _decision) = ws.slack.register_slack_draft(&asker, draft("acme", "C1"));

        let refused = ws.dispatch(crate::protocol::Command::RespondSlackPost {
            key: other,
            id,
            answer: SlackDraftAnswer::Approve,
        });

        assert!(
            matches!(refused, Err(crate::protocol::DispatchError::NoDraftWaiting { .. })),
            "another session's answer must be refused, not reported as landed: {refused:?}",
        );
        assert!(
            ws.slack.resolve_slack_draft(id, &asker, answered(true)),
            "and the draft is still the asking session's to answer",
        );
    }

    /// A send-back with nothing in it has no words to hand the agent, and
    /// resolving it would drop the reader's card for an answer that says
    /// nothing. The draft stays waiting so the field can be sent again.
    #[tokio::test]
    async fn an_empty_send_back_note_never_resolves_the_draft() {
        let (ws, _dir, _rx) = workspace_with_one_slack_workspace("acme");
        let caller = SessionSlot::thread("TestOrg", "forge", "caller");
        let (id, _decision) = ws.slack.register_slack_draft(&caller, draft("acme", "C1"));

        let refused = ws.dispatch(crate::protocol::Command::RespondSlackPost {
            key: caller.clone(),
            id,
            answer: SlackDraftAnswer::SendBack { note: "  \n ".to_owned() },
        });

        assert!(
            matches!(refused, Err(crate::protocol::DispatchError::EmptySlackFeedback { .. })),
            "an empty note is refused by name: {refused:?}",
        );
        assert!(
            ws.slack.resolve_slack_draft(id, &caller, answered(false)),
            "and the draft is still waiting for a real answer",
        );
    }

    /// **Every one of the subsystem's updates crosses to its own wire
    /// frame**, and the draft arm uses the answering send. An observer alone
    /// receives the frame and is reported as no answerer; the parking itself
    /// is pinned by the subsystem's own test.
    #[test]
    fn the_draft_updates_cross_to_their_wire_frames() {
        use crate::update_fanout::{SubscriberRole, UpdateFanout};

        let updates = UpdateFanout::default();
        let seq: Arc<Mutex<HashMap<SessionSlot, u64>>> = Arc::new(Mutex::new(HashMap::new()));
        let ports = SlackPorts::new(Arc::new(Mutex::new(None)), updates.clone(), seq);
        let key = SessionSlot::orchestrator("TestOrg", "forge");
        let draft = draft("acme", "C1");

        let mut observer = updates.subscribe(SubscriberRole::Observing);
        assert!(
            !ports.emit(SlackUpdate::PostPending { key: key.clone(), draft: draft.clone() }),
            "an observer alone cannot answer a held draft",
        );
        // The frame still reaches the observer - it draws no dock, and the
        // report says none took it.
        assert!(observer.try_recv().is_ok(), "the observer still sees the draft was raised");

        let mut answerer = updates.subscribe(SubscriberRole::Answering);
        assert!(
            ports.emit(SlackUpdate::PostPending { key: key.clone(), draft: draft.clone() }),
            "an answering subscriber makes the draft answerable",
        );
        match std::sync::Arc::unwrap_or_clone(answerer.try_recv().expect("the card").update) {
            SessionUpdate::SlackPostPending { key: got, draft: got_draft } => {
                assert_eq!(got, key, "the draft is addressed to the seat that asked");
                assert_eq!(got_draft.id, draft.id);
            }
            other => panic!("the held draft crossed as {other:?}"),
        }

        assert!(ports.emit(SlackUpdate::DraftResolved {
            key: key.clone(),
            id: draft.id,
            ending: SlackDraftEnding::Answered { approved: true },
        }));
        match std::sync::Arc::unwrap_or_clone(answerer.try_recv().expect("the ending").update) {
            SessionUpdate::SlackDraftResolved { key: got, id, ending } => {
                assert_eq!(got, key);
                assert_eq!(id, draft.id);
                assert_eq!(ending, SlackDraftEnding::Answered { approved: true });
            }
            other => panic!("the stand-down crossed as {other:?}"),
        }
    }

    /// `tokio::test`: starting a subsystem spawns a pump, which needs a
    /// runtime.
    #[tokio::test]
    async fn the_subsystem_does_not_start_without_subscriptions() {
        let (ws, _dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.start_slack_subsystem();
        assert!(
            ws.slack.pump_labels().is_empty(),
            "a pump with nothing to watch is a task that only burns a timer",
        );
    }

    #[tokio::test]
    async fn the_subsystem_starts_once_a_subscription_exists() {
        let (ws, _dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.slack.add_slack_subscription(sub_for("acme", None), true);

        ws.start_slack_subsystem();
        assert_eq!(
            ws.slack.pump_labels(),
            vec!["acme".to_owned()],
            "one pump for the one configured workspace",
        );

        let id = ws.slack.slack_subscriptions_for_project("acme")[0].id;
        ws.slack
            .remove_slack_subscription_owned_by("acme", id, None)
            .expect("the orchestrator's own row");
        ws.stop_slack_subsystem_if_idle();
        assert!(ws.slack.pump_labels().is_empty(), "the pump stops with its last subscription");
    }

    /// A followed thread is something to watch. A workspace whose only
    /// subscription is gone must still run its pump while a participant row
    /// exists, and must stop once the row ages out - the two gates move
    /// together, or #2877's participant path never runs.
    #[tokio::test]
    async fn the_subsystem_runs_for_a_followed_thread_with_no_subscription() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let ports = Arc::clone(&ws.slack_ports);
        let record = forge_primitives::slack::SlackThreadRecord {
            cursor: "100.0".to_owned(),
            generation: 0,
            dm_class: None,
            edit_watermark: None,
            anchors: Vec::new(),
            owners: Vec::new(),
            participants: vec![forge_primitives::slack::SlackThreadOwner {
                project: "forge".to_owned(),
                team_role: Some("tester".to_owned()),
            }],
            participating: true,
        };
        ports.set_thread("acme", "C1", "100.0", &record).expect("seed the thread");

        ws.start_slack_subsystem();
        assert_eq!(
            ws.slack.pump_labels(),
            vec!["acme".to_owned()],
            "a participant row keeps the workspace pumped with no subscription",
        );

        // The stop gate is the other half: a sibling unsubscribe or a
        // teardown calls it while the row is still there, and the pump must
        // survive that, or a participant-only workspace goes permanently
        // quiet.
        ws.stop_slack_subsystem_if_idle();
        assert_eq!(
            ws.slack.pump_labels(),
            vec!["acme".to_owned()],
            "the stop gate keeps a pump whose only work is a thread row",
        );

        ports.remove_thread("acme", "C1", "100.0").expect("remove the row");
        ws.stop_slack_subsystem_if_idle();
        assert!(
            ws.slack.pump_labels().is_empty(),
            "the pump stops with the last thread row, as it does with the last subscription",
        );
    }

    /// The port writes through to the real store: the sweep's backfill is
    /// what names a watched conversation, and a name that only lived in
    /// memory would come back unnamed after the restart that produced it.
    #[test]
    fn a_backfilled_conversation_name_reaches_the_store() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        ws.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);

        ws.slack.name_slack_conversation("acme", "C1", "alex-test");

        let db = ws.db.lock();
        let stored = crate::store::slack::list(db.as_ref().expect("db installed")).expect("list");
        let named = stored.iter().find_map(|sub| match &sub.target {
            SlackSubscriptionTarget::Conversation { id, name, .. } if id == "C1" => {
                Some(name.clone())
            }
            _ => None,
        });
        assert_eq!(
            named,
            Some(Some("alex-test".to_owned())),
            "the backfilled name is persisted, not only held in memory",
        );
    }

    /// **The port's guard spans the read and the write.** The subsystem's
    /// race witnesses run against a fake whose own mutex supplies the
    /// atomicity, so they cannot see `SlackPorts`. This drives the real port
    /// over a real store: one update's closure holds the guard while an
    /// unsubscribe reaches for the same row. A shape that takes the set
    /// under one lock and writes the row back under another lets the
    /// unsubscribe land between them, and the write-back resurrects the row
    /// the teardown just removed.
    ///
    /// Mutant: split the body into `self.list_subscriptions()` followed by
    /// `self.insert_subscription(...)` and the removal is undone.
    #[test]
    fn the_store_port_holds_its_lock_across_a_subscription_update() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        ws.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);
        let id = ws.slack.slack_subscriptions_for_project("forge")[0].id;
        let ports = Arc::clone(&ws.slack_ports);

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (removed_tx, removed_rx) = std::sync::mpsc::channel();
        let updater = {
            let ports = Arc::clone(&ports);
            std::thread::spawn(move || {
                ports.update_subscription(id, &mut |_sub| {
                    entered_tx.send(()).expect("the test is listening");
                    // Wait for the remover to have FINISHED, not to have
                    // started. A guarded port cannot let it finish, so this
                    // wait expires; a port that split the read and the write
                    // lets it finish, and the write below then resurrects
                    // the row. A started-only signal leaves the mutant's win
                    // to a timing race a loaded machine can lose.
                    let _ = removed_rx.recv_timeout(std::time::Duration::from_secs(5));
                })
            })
        };
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the update entered its closure");
        let remover = {
            let ports = Arc::clone(&ports);
            std::thread::spawn(move || {
                let removed = ports.remove_subscription(id);
                let _ = removed_tx.send(());
                removed
            })
        };
        assert_eq!(updater.join().expect("the updater finishes"), Ok(true));
        assert_eq!(remover.join().expect("the remover finishes"), Ok(true));

        let stored = ports.list_subscriptions().expect("list");
        assert!(
            stored.iter().all(|sub| sub.id != id),
            "the unsubscribe must not be undone by an update that read before it",
        );
    }

    /// **The thread port's guard spans the read and the write**, like the
    /// subscription port's above. This drives the real port over a real
    /// store: one update's closure holds the guard while a removal reaches
    /// for the same thread. A shape that reads the row under one lock and
    /// writes it back under another lets the removal land between them, and
    /// the write-back resurrects the row the removal took.
    ///
    /// Mutant: split the body into a `thread()` read followed by a
    /// `set_thread(...)` write and the removal is undone.
    #[test]
    fn the_store_port_holds_its_lock_across_a_thread_update() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let ports = Arc::clone(&ws.slack_ports);
        let record = forge_primitives::slack::SlackThreadRecord {
            cursor: "100.0".to_owned(),
            generation: 0,
            dm_class: None,
            edit_watermark: None,
            anchors: Vec::new(),
            owners: vec![forge_primitives::slack::SlackThreadOwner {
                project: "forge".to_owned(),
                team_role: None,
            }],
            participants: Vec::new(),
            participating: true,
        };
        ports.set_thread("acme", "C1", "100.0", &record).expect("seed the thread");

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (removed_tx, removed_rx) = std::sync::mpsc::channel();
        let updater = {
            let ports = Arc::clone(&ports);
            std::thread::spawn(move || {
                ports.update_thread("acme", "C1", "100.0", &mut |record| {
                    if let Some(record) = record.as_mut() {
                        record.owners.push(forge_primitives::slack::SlackThreadOwner {
                            project: "forge".to_owned(),
                            team_role: Some("b".to_owned()),
                        });
                    }
                    entered_tx.send(()).expect("the test is listening");
                    // The completion wait, for the reason the subscription
                    // test above states: a guarded port cannot let the
                    // removal finish, a split read/write can, and the write
                    // below then resurrects the row.
                    let _ = removed_rx.recv_timeout(std::time::Duration::from_secs(5));
                })
            })
        };
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the update entered its closure");
        let remover = {
            let ports = Arc::clone(&ports);
            std::thread::spawn(move || {
                let removed = ports.remove_thread("acme", "C1", "100.0");
                let _ = removed_tx.send(());
                removed
            })
        };
        assert!(
            updater
                .join()
                .expect("the updater finishes")
                .expect("the guarded update succeeds")
                .0
                .is_some(),
            "the row the update read is written back",
        );
        assert_eq!(remover.join().expect("the remover finishes"), Ok(true));
        assert_eq!(
            ports.thread("acme", "C1", "100.0").expect("read the row after both"),
            None,
            "the removal must not be undone by an update that read before it",
        );
    }

    fn anchor(
        owner: SlackThreadOwner,
        subscription: Uuid,
        class: ThreadAnchorClass,
    ) -> ThreadOwnerAnchor {
        ThreadOwnerAnchor::subscribed(owner, subscription, class)
    }

    fn seeded_row(
        anchors: Vec<ThreadOwnerAnchor>,
        owners: Vec<SlackThreadOwner>,
    ) -> SlackThreadRecord {
        SlackThreadRecord {
            cursor: "1700000000.000100".to_owned(),
            generation: 0,
            edit_watermark: None,
            anchors,
            owners,
            participants: Vec::new(),
            participating: false,
            dm_class: None,
        }
    }

    /// **The store's class conversion touches one subscription only.** A
    /// rewrite with `to = Some(Mention)` turns that subscription's
    /// all-watch anchors into mention anchors, and leaves another
    /// subscription's anchors and the delivery set alone. Production's
    /// narrowing passes `to = None` - a drop, not a conversion (#3229) -
    /// and the widening converts its Mention anchors back to AllWatch.
    #[test]
    fn the_store_convert_rewrites_only_that_subscriptions_class() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let ports = Arc::clone(&ws.slack_ports);
        let narrowed = Uuid::new_v4();
        let other = Uuid::new_v4();
        let a = SlackThreadOwner { project: "forge".to_owned(), team_role: Some("a".to_owned()) };
        let b = SlackThreadOwner { project: "forge".to_owned(), team_role: None };
        ports
            .set_thread(
                "acme",
                "C1",
                "100.0",
                &seeded_row(
                    vec![
                        anchor(a.clone(), narrowed, ThreadAnchorClass::AllWatch),
                        anchor(b.clone(), narrowed, ThreadAnchorClass::AllWatch),
                        anchor(a.clone(), other, ThreadAnchorClass::AllWatch),
                    ],
                    vec![a.clone(), b.clone()],
                ),
            )
            .expect("seed the thread");

        let rewrite = ports.rewrite_thread_anchors(
            "acme",
            narrowed,
            Some(ThreadAnchorClass::AllWatch),
            Some(ThreadAnchorClass::Mention),
        );
        assert_eq!(rewrite, ThreadAnchorRewrite::default(), "the watch narrows cleanly");

        let row = ports.thread("acme", "C1", "100.0").expect("read").expect("the row survives");
        assert_eq!(
            row.anchors,
            vec![
                anchor(a.clone(), narrowed, ThreadAnchorClass::Mention),
                anchor(b.clone(), narrowed, ThreadAnchorClass::Mention),
                anchor(a.clone(), other, ThreadAnchorClass::AllWatch),
            ],
            "only the narrowing subscription's class moved",
        );
        assert_eq!(row.owners, vec![a, b], "and the delivery set is unchanged");
    }

    /// **A removal drops only that subscription's anchors, and the next
    /// prune reconciles a dead id.** The rewrite keeps another anchor even
    /// when its subscription is not live (the rewrite is not the
    /// reconciler); the prune then drops the dead-id anchor, while a
    /// participant keeps its row alive and a row left with neither owner nor
    /// participant goes.
    #[test]
    fn a_removal_drops_only_that_subscriptions_anchors() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let ports = Arc::clone(&ws.slack_ports);
        let removed = Uuid::new_v4();
        let kept = Uuid::new_v4();
        let a = SlackThreadOwner { project: "forge".to_owned(), team_role: Some("a".to_owned()) };
        let joined = SlackThreadOwner { project: "forge".to_owned(), team_role: None };
        let mut shared = seeded_row(
            vec![
                anchor(a.clone(), removed, ThreadAnchorClass::Mention),
                anchor(a.clone(), kept, ThreadAnchorClass::AllWatch),
            ],
            vec![a.clone()],
        );
        shared.participants.push(joined);
        // A real join sets this: forge posted as the user, so the row is not
        // idle-pruned while the participant keeps it.
        shared.participating = true;
        ports.set_thread("acme", "C1", "100.0", &shared).expect("seed the shared row");
        let doomed =
            seeded_row(vec![anchor(a.clone(), removed, ThreadAnchorClass::Probe)], vec![a.clone()]);
        ports.set_thread("acme", "C1", "200.0", &doomed).expect("seed the doomed row");

        let rewrite = ports.rewrite_thread_anchors("acme", removed, None, None);
        assert_eq!(rewrite.error, None, "the subscription goes");
        let drops = rewrite.removed;
        assert_eq!(
            drops,
            vec![ThreadRowDrop {
                conversation: "C1".to_owned(),
                parent_ts: "200.0".to_owned(),
                generation: 0,
                cursor: "1700000000.000100".to_owned(),
                participating: false,
            }],
            "the emptied row comes back for the caller's drop contract",
        );

        // The rewrite drops the removed subscription's anchors only; the
        // kept id is not reconciled here.
        let row = ports
            .thread("acme", "C1", "100.0")
            .expect("read")
            .expect("the participant keeps its row");
        assert_eq!(
            row.anchors,
            vec![anchor(a.clone(), kept, ThreadAnchorClass::AllWatch)],
            "only the kept subscription's anchor remains",
        );
        assert_eq!(row.owners, vec![a.clone()], "the owner it alone anchored stays");
        assert!(
            ports.thread("acme", "C1", "200.0").expect("read").is_none(),
            "a row left with no owners and no participants is removed",
        );

        // The kept subscription is not live, so the prune reconciles it away;
        // the participant keeps the row.
        ws.slack.prune_slack_threads("acme");
        let row = ports
            .thread("acme", "C1", "100.0")
            .expect("read")
            .expect("the participant still keeps its row");
        assert!(row.anchors.is_empty(), "the dead-id anchor is dropped by the prune");
        assert!(row.owners.is_empty(), "and its owner leaves the delivery set");
        assert_eq!(row.participants.len(), 1, "participants are not anchors and survive");
    }

    /// **A follow landing mid-rewrite is not overwritten.** The rewrite
    /// re-reads each row inside one guarded update, so an anchor written
    /// while it is between rows survives; a stale copy written back would
    /// have dropped it. **The race is aimed at the row still ahead of the
    /// pass**, not a fixed one: the pause reports the row it just finished
    /// and the racer follows the other, so the test exercises the
    /// protection under either key order rather than passing trivially
    /// when the store lists the racer's row last.
    #[test]
    fn a_follow_that_lands_mid_rewrite_keeps_its_anchor() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let ports = Arc::clone(&ws.slack_ports);
        let narrowed = Uuid::new_v4();
        let a = SlackThreadOwner { project: "forge".to_owned(), team_role: Some("a".to_owned()) };
        for parent in ["100.0", "200.0"] {
            ports
                .set_thread(
                    "acme",
                    "C1",
                    parent,
                    &seeded_row(
                        vec![anchor(a.clone(), narrowed, ThreadAnchorClass::AllWatch)],
                        vec![a.clone()],
                    ),
                )
                .expect("seed the thread");
        }
        // Between the first row and the second, a follow anchors the second
        // row through a subscription of its own. The subscription is live:
        // the follow path refuses an anchor whose subscription is gone, and
        // the watch that supplies a follow in production always holds one.
        let race_watch = ws.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("race"),
            "C2",
            SlackWatchMode::All,
            false,
        );
        let racing = Arc::clone(&ws);
        let racer =
            SlackThreadOwner { project: "forge".to_owned(), team_role: Some("race".to_owned()) };
        pause_rewrite_between_rows_for_test(move |worked| {
            // The row still ahead of the pass is whichever one it has not
            // reported. Following that row puts the race mid-pass whatever
            // order the store lists keys in; a fixed ts would race only in
            // one order and pass without exercising anything in the other.
            let target = if worked == "100.0" { "200.0" } else { "100.0" };
            let before = racing
                .slack_ports
                .thread("acme", "C1", target)
                .expect("read the target row")
                .expect("the target row exists");
            assert!(
                before.anchors.iter().any(|held| {
                    held.owner().team_role.as_deref() == Some("a")
                        && held.class() == ThreadAnchorClass::AllWatch
                }),
                "precondition: the pause fires before the rewrite reaches {target}",
            );
            racing.slack.follow_slack_thread(
                "acme",
                "C1",
                target,
                &ThreadOwnerAnchor::subscribed(
                    racer.clone(),
                    race_watch.id,
                    ThreadAnchorClass::Probe,
                ),
                "1700000000.000200",
            );
        });

        let rewrite = ports.rewrite_thread_anchors(
            "acme",
            narrowed,
            Some(ThreadAnchorClass::AllWatch),
            Some(ThreadAnchorClass::Mention),
        );
        assert_eq!(rewrite, ThreadAnchorRewrite::default(), "the watch narrows cleanly");

        let mut hit_rows = 0;
        for parent in ["100.0", "200.0"] {
            let row = ports.thread("acme", "C1", parent).expect("read").expect("the row survives");
            assert!(
                row.anchors.iter().any(|held| held.owner().team_role.as_deref() == Some("a")
                    && held.class() == ThreadAnchorClass::Mention),
                "the rewrite's own change landed on {parent}: {:?}",
                row.anchors,
            );
            if row.anchors.iter().any(|held| {
                held.owner().team_role.as_deref() == Some("race")
                    && held.class() == ThreadAnchorClass::Probe
            }) {
                hit_rows += 1;
                assert_eq!(row.owners.len(), 2, "the raced row keeps both destinations");
            } else {
                assert_eq!(row.owners.len(), 1, "the row the follow did not target keeps one");
            }
        }
        assert_eq!(hit_rows, 1, "the racer's follow landed on exactly one row");
    }

    /// **A mentions-anchored row survives a watch call.** The round-2 prune
    /// decided owners from the live subscription set, so a mention anchor
    /// vanished on any watch pass; the rewrite now touches only the
    /// subscription whose watch moved, and a class it does not hold.
    #[test]
    fn a_mentions_anchored_row_survives_a_watch_call() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let ports = Arc::clone(&ws.slack_ports);
        let mentions = Uuid::new_v4();
        let widened = Uuid::new_v4();
        let a = SlackThreadOwner { project: "forge".to_owned(), team_role: Some("a".to_owned()) };
        ports
            .set_thread(
                "acme",
                "C1",
                "100.0",
                &seeded_row(
                    vec![anchor(a.clone(), mentions, ThreadAnchorClass::Mention)],
                    vec![a.clone()],
                ),
            )
            .expect("seed the mention-anchored row");

        // Another subscription's watch call, in both shapes a watch change
        // can take: a narrowing and a removal.
        let rewrite = ports.rewrite_thread_anchors(
            "acme",
            widened,
            Some(ThreadAnchorClass::Mention),
            Some(ThreadAnchorClass::AllWatch),
        );
        assert_eq!(rewrite, ThreadAnchorRewrite::default(), "another watch widens cleanly");
        let rewrite = ports.rewrite_thread_anchors("acme", widened, None, None);
        assert_eq!(rewrite, ThreadAnchorRewrite::default(), "another watch goes");

        let row = ports.thread("acme", "C1", "100.0").expect("read").expect("the row survives");
        assert_eq!(
            row.anchors,
            vec![anchor(a.clone(), mentions, ThreadAnchorClass::Mention)],
            "the mention anchor is untouched by a watch call it does not belong to",
        );
        assert_eq!(row.owners, vec![a], "and its owner still receives the thread");
    }

    /// **A legacy row is not the rewrite's to touch.** A row with owners
    /// and no anchors predates anchoring; no subscription can claim it, and
    /// the rewrite leaves both the row and its delivery set as they are.
    #[test]
    fn a_legacy_row_survives_the_rewrite() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let ports = Arc::clone(&ws.slack_ports);
        let a = SlackThreadOwner { project: "forge".to_owned(), team_role: None };
        ports
            .set_thread("acme", "C1", "100.0", &seeded_row(Vec::new(), vec![a.clone()]))
            .expect("seed the legacy row");

        let rewrite = ports.rewrite_thread_anchors("acme", Uuid::new_v4(), None, None);
        assert_eq!(rewrite, ThreadAnchorRewrite::default(), "a removal runs cleanly");

        let row = ports.thread("acme", "C1", "100.0").expect("read").expect("the row survives");
        assert!(row.anchors.is_empty(), "still unanchored");
        assert_eq!(row.owners, vec![a], "and its pre-anchor owner is untouched");
    }

    /// **A mid-pass store failure keeps the removals already made.** Each
    /// row is deleted as its guarded update lands; a failure on a later row
    /// must hand back the rows already removed so the caller's drop contract
    /// can settle them - they are gone from the store whatever stopped the
    /// pass.
    #[test]
    fn a_mid_pass_rewrite_failure_keeps_the_removals_already_made() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let ports = Arc::clone(&ws.slack_ports);
        let subscription = Uuid::new_v4();
        let a = SlackThreadOwner { project: "forge".to_owned(), team_role: Some("a".to_owned()) };
        for parent in ["100.0", "200.0"] {
            ports
                .set_thread(
                    "acme",
                    "C1",
                    parent,
                    &seeded_row(
                        vec![anchor(a.clone(), subscription, ThreadAnchorClass::AllWatch)],
                        vec![a.clone()],
                    ),
                )
                .expect("seed the thread");
        }
        fail_rewrite_row_at_for_test(2);

        let rewrite = ports.rewrite_thread_anchors("acme", subscription, None, None);

        assert!(rewrite.error.is_some(), "the second row's update failed");
        assert_eq!(
            rewrite.removed.len(),
            1,
            "the first row's removal comes back with the error: {rewrite:?}",
        );
        let first = rewrite.removed.first().expect("one removal");
        assert!(
            ports.thread("acme", "C1", &first.parent_ts).expect("read").is_none(),
            "the removed row is gone from the store",
        );
        let untouched = if first.parent_ts == "100.0" { "200.0" } else { "100.0" };
        assert!(
            ports.thread("acme", "C1", untouched).expect("read").is_some(),
            "the row the pass never reached stands",
        );
    }

    /// **A no-op update reports no write.** Every thread write is a redb
    /// commit, an fsync on the async executor, and the probe re-follows its
    /// newest page every minute; an update whose closure changed nothing
    /// must say it did not land rather than pay for the commit.
    #[test]
    fn a_noop_thread_update_reports_no_write() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let ports = Arc::clone(&ws.slack_ports);
        let a = SlackThreadOwner { project: "forge".to_owned(), team_role: Some("a".to_owned()) };
        let record = seeded_row(
            vec![anchor(a.clone(), Uuid::new_v4(), ThreadAnchorClass::AllWatch)],
            vec![a.clone()],
        );
        ports.set_thread("acme", "C1", "100.0", &record).expect("seed the row");

        let (read, landed) = ports
            .update_thread("acme", "C1", "100.0", &mut |_: &mut Option<SlackThreadRecord>| {})
            .expect("the no-op update answers");

        assert_eq!(read, Some(record), "the row is handed back as it stands");
        assert!(!landed, "and the no-op reported no write");
    }

    /// Unsubscribing the last subscription covering a conversation clears
    /// its cursor through the port, so "has cursor" means a live pending
    /// window and a later subscriber starts fresh instead of replaying the
    /// gap.
    #[test]
    fn unsubscribing_the_last_subscription_clears_the_conversation_cursor() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        ws.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);
        ws.slack.set_slack_watermark("acme", "C1", "100.0");
        ws.slack_ports
            .set_history_resume("acme", "C1", Some("3"))
            .expect("seed a history page cursor");

        let id = ws.slack.slack_subscriptions_for_project("forge")[0].id;
        assert!(ws.slack.remove_slack_subscription_owned_by("forge", id, None).is_some());

        let db = ws.db.lock();
        assert_eq!(
            crate::store::slack::watermark(db.as_ref().expect("db installed"), "acme", "C1")
                .expect("read"),
            None,
            "a cursor with no watcher is a stale backlog waiting to replay",
        );
        assert_eq!(
            crate::store::slack::history_resume(db.as_ref().expect("db installed"), "acme", "C1")
                .expect("read"),
            None,
            "and the history page cursor goes with it: a re-subscriber must not resume at a \
             page of the old backlog",
        );
    }

    /// A row written before the edit stamp was stored has none. Its cursor
    /// is the last position the row judged, so it reads as its stamp through
    /// the port, and the seed is written back.
    #[test]
    fn a_thread_row_without_a_stored_edit_stamp_reads_its_cursor() {
        let (ws, dir, _rx) = workspace_with_one_slack_workspace("acme");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        // The shape a row written before the field existed has: no key at
        // all, not a null. Serde reads both as no stamp, but only the absent
        // key pins the migration this row is.
        let legacy = r#"{"cursor":"500.0","owners":[{"project":"forge","team_role":"tester"}],"participating":true}"#;
        {
            let db = ws.db.lock();
            let db = db.as_ref().expect("db installed");
            let txn = db.database().begin_write().expect("begin a write");
            {
                let table: redb::TableDefinition<&str, &str> =
                    redb::TableDefinition::new("slack_threads");
                let mut table = txn.open_table(table).expect("open the thread table");
                table.insert("acme\u{0}C1\u{0}100.0", legacy).expect("insert the legacy row");
            }
            txn.commit().expect("commit the legacy row");
        }
        // The row really has no stamp before the read: without this the
        // assertion below could pass on a row that already carried one.
        let stored = {
            let db = ws.db.lock();
            crate::store::slack::thread(db.as_ref().expect("db installed"), "acme", "C1", "100.0")
                .expect("read")
                .expect("the legacy row decodes")
        };
        assert_eq!(stored.edit_watermark, None, "an absent key reads as no stamp");

        let host = forge_tools::slack::SlackSubsystemHost::new(&ws.slack);
        assert_eq!(
            host.thread_edit_watermark("acme", "C1", "100.0").as_deref(),
            Some("500.0"),
            "an older row judges up to its cursor, not from the beginning",
        );
        let seeded = {
            let db = ws.db.lock();
            crate::store::slack::thread(db.as_ref().expect("db installed"), "acme", "C1", "100.0")
                .expect("read")
                .expect("the row survives")
        };
        assert_eq!(
            seeded.edit_watermark.as_deref(),
            Some("500.0"),
            "and the seed is persisted, so the next restart reads it back",
        );
    }

    /// The one `ConnectorSubscriptionsChanged` on a test's update stream, as
    /// its key and the two sets it announces.
    fn next_connectors_changed(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::SeatUpdate>,
    ) -> (SessionSlot, Vec<forge_primitives::GotifySubscription>, Vec<SlackSubscription>) {
        match rx.try_recv().map(|frame| std::sync::Arc::unwrap_or_clone(frame.update)) {
            Ok(crate::protocol::SessionUpdate::ConnectorSubscriptionsChanged {
                key,
                gotify,
                slack,
            }) => (key, gotify, slack),
            other => {
                panic!("expected a ConnectorSubscriptionsChanged on the stream, got {other:?}")
            }
        }
    }

    /// A slack subscribe, a watch that moves a mode, an unsubscribe and a
    /// thread teardown each announce the project's connector sets on its
    /// orchestrator seat - both connectors, because the section a client patches is
    /// one - and a watch that moves nothing announces nothing.
    ///
    /// Mutants: drop any one emission; announce a set taken before the
    /// write; announce a same-mode watch, which is a write the section did
    /// not move for.
    #[test]
    fn every_slack_write_announces_the_projects_subscriptions() {
        let (ws, _dir, mut rx) = workspace_with_one_slack_workspace("acme");
        ws.seed_test_project("forge", "/tmp/tp-slack");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");

        ws.slack.add_slack_subscription(sub_for("forge", None), true);
        let (key, gotify, slack) = next_connectors_changed(&mut rx);
        assert_eq!(key, orchestrator, "a subscribe routes on the project's orchestrator seat");
        assert_eq!(slack.len(), 1, "and carries the set the core now holds");
        assert!(gotify.is_empty(), "beside the sibling connector's own set");

        // A watch of a conversation lands as a new record.
        let watched = ws.slack.watch_slack_conversation(
            "acme",
            "forge",
            None,
            "C1",
            SlackWatchMode::All,
            true,
        );
        let id = watched.id;
        let (_, _, slack) = next_connectors_changed(&mut rx);
        assert!(slack.iter().any(|sub| sub.id == id), "a new watch is announced: {slack:?}");

        // The same watch again moves nothing, so it announces nothing.
        let same = ws.slack.watch_slack_conversation(
            "acme",
            "forge",
            None,
            "C1",
            SlackWatchMode::All,
            true,
        );
        assert_eq!(same.id, id, "precondition: the watch found the record it had");
        let announced = rx.try_recv();
        assert!(
            announced.is_err(),
            "a watch that moved nothing announces nothing, and this was: {announced:?}",
        );

        // A watch whose mode differs is the one write that changes an
        // existing record, and it is announced as the moved set.
        ws.slack.watch_slack_conversation(
            "acme",
            "forge",
            None,
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );
        let (_, _, slack) = next_connectors_changed(&mut rx);
        assert!(
            slack.iter().any(|sub| {
                sub.id == id
                    && sub.target
                        == SlackSubscriptionTarget::Conversation {
                            id: "C1".to_owned(),
                            name: None,
                            mode: SlackWatchMode::MentionsOnly,
                        }
            }),
            "the mode the watch moved to is what is announced: {slack:?}",
        );

        assert!(
            ws.slack.remove_slack_subscription_owned_by("forge", id, None).is_some(),
            "precondition: the orchestrator removes its own subscription",
        );
        let (_, _, slack) = next_connectors_changed(&mut rx);
        assert!(
            slack.iter().all(|sub| sub.id != id),
            "an unsubscribe announces the set it left behind: {slack:?}",
        );

        assert!(
            ws.slack.remove_slack_subscription_owned_by("forge", Uuid::new_v4(), None).is_none(),
            "precondition: no subscription carries the id",
        );
        let announced = rx.try_recv();
        assert!(
            announced.is_err(),
            "a refused unsubscribe announces nothing, and this was: {announced:?}",
        );
    }

    /// A name heal is the COMMON way a set moves, and the client draws the
    /// name - so a heal that announces nothing leaves the row unnamed until
    /// some unrelated write.
    #[test]
    fn a_name_heal_announces_the_projects_subscriptions() {
        let (ws, _dir, mut rx) = workspace_with_one_slack_workspace("acme");
        ws.seed_test_project("forge", "/tmp/tp-slack-heal");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");

        let id = ws
            .slack
            .watch_slack_conversation("acme", "forge", None, "C1", SlackWatchMode::All, true)
            .id;
        let (_, _, slack) = next_connectors_changed(&mut rx);
        assert!(
            slack.iter().any(|sub| sub.id == id),
            "precondition: the watch announced the record it created, unnamed: {slack:?}",
        );

        ws.slack.name_slack_conversation("acme", "C1", "general");
        let (announced_key, _, slack) = next_connectors_changed(&mut rx);
        assert_eq!(announced_key, orchestrator, "a heal routes on the project's orchestrator seat");
        assert!(
            slack.iter().any(|sub| {
                sub.id == id
                    && sub.target
                        == SlackSubscriptionTarget::Conversation {
                            id: "C1".to_owned(),
                            name: Some("general".to_owned()),
                            mode: SlackWatchMode::All,
                        }
            }),
            "and carries the name the heal wrote: {slack:?}",
        );

        // A second heal with the same name touches no record - only unnamed
        // ones are healed - so it announces nothing.
        ws.slack.name_slack_conversation("acme", "C1", "general");
        let announced = rx.try_recv();
        assert!(
            announced.is_err(),
            "a heal that named nothing new announces nothing, and this was: {announced:?}",
        );
    }

    /// A thread teardown announces the subscriptions it left, which is the
    /// other door the section moves through - and one that matched nothing
    /// announces nothing.
    #[test]
    fn a_slack_teardown_announces_the_survivors() {
        let (ws, _dir, mut rx) = workspace_with_one_slack_workspace("acme");
        ws.seed_test_project("forge", "/tmp/tp-slack-teardown");
        let view_key = ws.project_key_for_name("forge").expect("seeded project");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");

        ws.slack.add_slack_subscription(sub_for("forge", None), true);
        ws.slack.add_slack_subscription(sub_for("forge", Some("reviewer")), true);
        let (_, _, slack) = next_connectors_changed(&mut rx);
        assert_eq!(slack.len(), 1, "precondition: the orchestrator's subscribe announced it");
        let (_, _, slack) = next_connectors_changed(&mut rx);
        assert_eq!(slack.len(), 2, "precondition: and the thread's announced the whole set");

        ws.remove_slack_subscriptions_for_thread(&view_key, "reviewer");
        let (announced_key, _, slack) = next_connectors_changed(&mut rx);
        assert_eq!(
            announced_key, orchestrator,
            "a teardown routes on the project's orchestrator seat"
        );
        assert!(
            slack.iter().all(|sub| sub.team_role.is_none()),
            "and announces what the teardown left: {slack:?}",
        );

        // A teardown matching no subscription of that label is not a write,
        // so it announces nothing.
        ws.remove_slack_subscriptions_for_thread(&view_key, "nobody");
        let announced = rx.try_recv();
        assert!(
            announced.is_err(),
            "a teardown that took nothing announces nothing, and this was: {announced:?}",
        );
    }

    /// The real port answers the no-store defaults: a run whose database
    /// could not open reads as holding nothing, not as holding empty-but-live
    /// state. A wrong default would let a degraded run believe it has
    /// cursors, which a later store write would then treat as real.
    #[test]
    fn the_store_port_answers_the_no_store_defaults() {
        let ports = SlackPorts::new(
            Arc::new(Mutex::new(None)),
            UpdateFanout::default(),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut nothing = |_: &mut Option<SlackThreadRecord>| {};

        assert!(!ports.available(), "no database means no store");
        assert_eq!(ports.watermark("acme", "C1").expect("default"), None);
        assert!(ports.set_watermark("acme", "C1", "1.0").is_ok());
        assert!(!ports.remove_watermark("acme", "C1").expect("default"));
        assert!(ports.watermark_conversations("acme").expect("default").is_empty());
        assert_eq!(ports.thread("acme", "C1", "100.0").expect("default"), None);
        let record = SlackThreadRecord {
            cursor: "1.0".to_owned(),
            generation: 0,
            dm_class: None,
            edit_watermark: None,
            anchors: Vec::new(),
            owners: Vec::new(),
            participants: Vec::new(),
            participating: false,
        };
        assert!(ports.set_thread("acme", "C1", "100.0", &record).is_ok());
        assert_eq!(
            ports.update_thread("acme", "C1", "100.0", &mut nothing).expect("default"),
            (None, false)
        );
        assert!(ports.threads_for("acme", "C1").expect("default").is_empty());
        assert!(ports.threads_for_workspace("acme").expect("default").is_empty());
        assert!(!ports.remove_thread("acme", "C1", "100.0").expect("default"));
        assert!(!ports.own_post_by("acme", "C1", "1.0", None).expect("default"));
        assert!(ports.record_own_post("acme", "C1", "1.0", 42, None).is_ok());
        assert!(ports.list_subscriptions().expect("default").is_empty());
        assert!(!ports.remove_subscription(Uuid::new_v4()).expect("default"));
        assert!(
            ports.insert_subscription(&sub_for_conversation("forge", None, "C1")).is_ok(),
            "a write with no store is a silent success, the port's default",
        );
        assert!(
            !ports
                .update_subscription(Uuid::new_v4(), &mut |_: &mut SlackSubscription| {})
                .expect("default"),
        );
    }

    /// **The two sweep marks round-trip through the port by kind and
    /// scope.** A store that swapped them would degrade to "no mark" and
    /// re-serve the listing head every pass.
    #[test]
    fn the_sweep_marks_round_trip_through_the_port_by_kind_and_scope() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("open db");
        let ports = SlackPorts::new(
            Arc::new(Mutex::new(Some(db))),
            UpdateFanout::default(),
            Arc::new(Mutex::new(HashMap::new())),
        );

        ports.set_sweep_resume("acme", "conversations", Some("C1")).expect("set");
        ports.set_thread_resume("acme", "conversations", Some("C1\u{0}400.0")).expect("set");
        ports.set_sweep_resume("acme", "dms", Some("D1")).expect("set");

        assert_eq!(
            ports.sweep_resume("acme", "conversations").expect("read").as_deref(),
            Some("C1"),
        );
        assert_eq!(
            ports.thread_resume("acme", "conversations").expect("read").as_deref(),
            Some("C1\u{0}400.0"),
            "the thread mark is its own kind, not the conversation's",
        );
        assert_eq!(ports.sweep_resume("acme", "dms").expect("read").as_deref(), Some("D1"));
        assert_eq!(
            ports.thread_resume("acme", "dms").expect("read"),
            None,
            "one scope's thread mark is not another scope's",
        );
        assert_eq!(
            ports.sweep_resume("beta", "conversations").expect("read"),
            None,
            "another workspace is not this one's",
        );
    }

    /// The reload moves the subsystem's own copy of `[[slack]]`: a dropped
    /// mirror line would freeze a workspace's idle window and stale age at
    /// the values it booted with.
    #[test]
    fn a_reload_moves_the_slack_config_mirror() {
        let dir = tempfile::tempdir().expect("tempdir");
        let write = |hours: u64| {
            std::fs::write(
                crate::config::forge_data_dir(dir.path()).join("forge.toml"),
                format!(
                    r#"
[[orgs]]
name = "Default"
accounts = ["Personal"]

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"

[[accounts]]
display_name = "Personal"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[slack]]
workspace = "acme"
token = "xoxp-test"
stale_after_hours = {hours}
"#
                ),
            )
            .expect("write forge.toml");
        };
        let _ = crate::config::ensure_forge_data_dir(dir.path());
        write(6);
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        assert_eq!(
            ws.slack.slack_stale_after("acme"),
            Duration::from_secs(6 * 3_600),
            "the boot value comes from the file",
        );

        write(12);
        ws.reload_config().expect("the new file is valid");

        assert_eq!(
            ws.slack.slack_stale_after("acme"),
            Duration::from_secs(12 * 3_600),
            "the reload moves the subsystem's own copy, not only the workspace's",
        );
    }

    /// The delivery seam carries the caller's project, owner and messages
    /// into the session in order - offline, against a running orchestrator, where
    /// the echoed block is observable without a live Slack workspace.
    #[test]
    fn the_delivery_seam_hands_the_batch_to_the_session_in_order() {
        let (ws, _dir, mut rx) = workspace_with_one_slack_workspace("acme");
        ws.seed_test_project("orcproj", "/tmp/slack-delivery-seam");
        ws.record_connected_session("/tmp/slack-delivery-seam", "orchestrator-uuid", None);
        let orchestrator_key = SessionSlot::orchestrator("TestOrg", "orcproj");
        let (handle, _agent_rx) = Workspace::testing_stub_handle();
        ws.pool.lock().insert(
            orchestrator_key.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::new(handle),
                account: forge_gateway::AccountKey("test".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "pooled-session".to_owned(),
            },
        );
        ws.mark_session_connected_for_test(&orchestrator_key, "orchestrator-uuid");
        ws.enable_test_dispatch_intercept();

        let messages = vec![
            message_saying("C1", "100.0", "first"),
            message_saying("C1", "101.0", "second"),
            message_saying("C1", "102.0", "third"),
        ];
        match ws.slack_ports.deliver(
            "orcproj",
            None,
            &messages,
            forge_tools::slack::DeliveryClass::EveryReply,
            &[],
        ) {
            forge_tools::slack::SlackDelivery::Held { dispatched, held } => {
                assert!(dispatched.is_empty(), "accepted at the route is not done");
                assert_eq!(
                    held,
                    vec!["100.0".to_owned(), "101.0".to_owned(), "102.0".to_owned()],
                    "the cursor waits for every prompt in the batch to start",
                );
            }
            forge_tools::slack::SlackDelivery::Committed { .. } => {
                panic!("a routed delivery answers Held until it starts")
            }
            forge_tools::slack::SlackDelivery::Failed => panic!("the orchestrator is running"),
        }

        let mut prose = None;
        while let Ok(frame) = rx.try_recv() {
            if let crate::protocol::SessionUpdate::SlackMessageAppended { key, prose: text, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && key == orchestrator_key
            {
                prose = Some(text);
            }
        }
        let prose = prose.expect("the delivery echoes the block it handed the orchestrator");
        let first = prose.find("first").expect("the first message is in the block");
        let second = prose.find("second").expect("the second message is in the block");
        let third = prose.find("third").expect("the third message is in the block");
        assert!(first < second && second < third, "the messages keep their order: {prose}");
    }

    /// The workspace label the live test configures, and the project whose
    /// running orchestrator receives the block.
    const LIVE_WORKSPACE: &str = "live-test";
    const LIVE_PROJECT_PATH: &str = "/tmp/forge-slack-live";

    /// Layer-below integration test: a real Slack workspace, a real sweep,
    /// and the block the session is handed.
    ///
    /// Opt-in, because it needs three things a CI machine has not - a user
    /// token, a bot token, and a channel the bot can post into. Absent any
    /// of them it skips, so the suite stays green without them:
    ///
    /// ```text
    /// SLACK_TEST_USER_TOKEN=... SLACK_TEST_BOT_TOKEN=... SLACK_TEST_CHANNEL=... \
    ///     cargo nextest run -p forge-workspace slack_live_bundle
    /// ```
    ///
    /// The bot posts and the user reads, so the reader never filters the
    /// poster's own messages out of the sweep.
    #[tokio::test]
    async fn slack_live_bundle_delivers_a_conversations_news_as_one_block() {
        let (Ok(user_token), Ok(bot_token), Ok(channel_name)) = (
            std::env::var("SLACK_TEST_USER_TOKEN"),
            std::env::var("SLACK_TEST_BOT_TOKEN"),
            std::env::var("SLACK_TEST_CHANNEL"),
        ) else {
            eprintln!(
                "skipping slack_live_bundle: set SLACK_TEST_USER_TOKEN, SLACK_TEST_BOT_TOKEN \
                 and SLACK_TEST_CHANNEL to run it against a real workspace",
            );
            return;
        };
        // The sweep's own log is the only place a live failure says why, so
        // run this test with the log visible: `--no-capture`.
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(std::io::stderr)
            .try_init();

        let http = reqwest::Client::builder().build().expect("an http client");
        let bot = forge_tools::slack::SlackClient::new(http.clone(), bot_token);
        let user = forge_tools::slack::SlackClient::new(http, user_token.clone());

        // Either the id or the name, since Slack hands out the first and a
        // person reads the second.
        let channel = bot
            .list_conversations()
            .await
            .expect("the bot reads its own channels")
            .0
            .into_iter()
            .find(|conversation| {
                conversation.id == channel_name
                    || conversation.name.as_deref() == Some(channel_name.as_str())
            })
            .expect("the channel SLACK_TEST_CHANNEL names is one the bot is in");
        let conversation_id = channel.id.clone();
        // The name the header should carry, which is not the id: asserting
        // the id would pass on the header's `id` field alone.
        let channel_label = channel.name.clone().unwrap_or_else(|| conversation_id.clone());

        // Everything at or below this is old news, so the sweep's news is
        // exactly what is posted below.
        let watermark = user
            .history(&conversation_id, None, None, 1, None)
            .await
            .expect("the user reads the channel")
            .messages
            .first()
            .map_or_else(|| "0".to_owned(), |message| message.ts.clone());

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("the clock is past the epoch")
            .as_secs();
        let texts: Vec<String> = (1..=3).map(|n| format!("live bundle {n} {stamp}")).collect();
        let mut posted = Vec::new();
        for text in &texts {
            posted.push(
                bot.post_message(&conversation_id, text, None).await.expect("the bot posts").ts,
            );
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.slack = vec![SlackConfig {
            workspace: LIVE_WORKSPACE.to_owned(),
            token: user_token,
            app_token: None,
            poll_seconds: 1,
            dm_poll_seconds: 1,
            thread_idle_days: 14,
            stale_after_hours: 24,
        }];
        let (ws, mut update_rx) =
            Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub config's [[slack]] entries are well-formed");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );

        // The own id is what boot's auth probe caches; without it the sweep
        // refuses the tick rather than echo the user's own posts back.
        let own_id = user.auth_test().await.expect("the user token proves").user_id;
        ws.slack.seed_user_id(LIVE_WORKSPACE, &own_id);

        ws.seed_test_project("live", LIVE_PROJECT_PATH);
        let mut sub = sub_for_conversation("live", None, &conversation_id);
        sub.workspace = LIVE_WORKSPACE.to_owned();
        ws.slack.add_slack_subscription(sub, true);
        ws.slack.set_slack_watermark(LIVE_WORKSPACE, &conversation_id, &watermark);
        // Checked before the pump starts: a subscription filed under another
        // workspace leaves the sweep with nothing to do, which it does in
        // silence and which reads from the outside as a connector that never
        // delivers.
        assert_eq!(
            ws.slack.slack_subscriptions_for_project("live").len(),
            1,
            "the subscription has to be in the workspace the pump sweeps",
        );

        // A running orchestrator is where the block lands. The dispatch is
        // intercepted so the test never spawns a child.
        ws.record_connected_session(LIVE_PROJECT_PATH, "live-orchestrator", None);
        let orchestrator_key = SessionSlot::orchestrator("TestOrg", "live");
        let (handle, _agent_rx) = Workspace::testing_stub_handle();
        ws.pool.lock().insert(
            orchestrator_key.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::new(handle),
                account: forge_gateway::AccountKey("test".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "live-orchestrator".to_owned(),
            },
        );
        ws.mark_session_connected_for_test(&orchestrator_key, "live-orchestrator");
        ws.enable_test_dispatch_intercept();

        let host: Arc<dyn forge_tools::slack::SlackHost> =
            Arc::new(forge_tools::slack::SlackSubsystemHost::new(&ws.slack));
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let pump = tokio::spawn(forge_tools::slack::run_workspace_pump(
            host,
            LIVE_WORKSPACE.to_owned(),
            1,
            1,
            0,
            shutdown_rx,
        ));

        let mut delivered = None;
        for _ in 0..600 {
            while let Ok(frame) = update_rx.try_recv() {
                if let crate::protocol::SessionUpdate::SlackMessageAppended { prose, .. } =
                    std::sync::Arc::unwrap_or_clone(frame.update)
                {
                    delivered = Some(prose);
                }
            }
            if delivered.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = shutdown_tx.send(());
        let _ = pump.await;

        let prose = delivered.expect("the sweep delivered the block the session is handed");
        assert!(
            prose.contains(&format!("({} messages)", texts.len())),
            "one block holding all three: {prose}",
        );
        assert!(prose.contains(&channel_label), "the header names the channel: {prose}");
        // The shape, line by line: a collapse that delivered only the newest
        // message would still carry its own text and ts, so the count is
        // what says all three arrived.
        let members = prose.lines().filter(|line| line.contains(" [ts ")).count();
        assert_eq!(members, texts.len(), "one member line per posted message: {prose}");
        for (index, text) in texts.iter().enumerate() {
            assert!(prose.contains(text.as_str()), "member {index} is in the block: {prose}");
            assert!(
                prose.contains(&posted[index]),
                "and keeps its own ts, so the agent can answer it alone: {prose}",
            );
        }
    }

    /// A log sink the live socket test can read back, so the proof carries
    /// the pump's own records and their timestamps.
    #[derive(Clone, Default)]
    struct CapturedLogs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedLogs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log lock").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
        type Writer = CapturedLogs;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    impl CapturedLogs {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().expect("log lock")).into_owned()
        }
    }

    /// Prints the pump's own records when it drops, so a live test that
    /// panics still leaves the log on screen: the transcript is where a
    /// live failure says why.
    struct DumpLogsOnDrop(CapturedLogs);

    impl Drop for DumpLogsOnDrop {
        fn drop(&mut self) {
            let all = self.0.text();
            let lines: Vec<&str> = all
                .lines()
                .filter(|line| {
                    line.contains("slack_socket")
                        || line.contains("slack event delivered")
                        || line.contains("slack DM sweep")
                        || line.contains("slack sweep")
                        || line.contains("slack_watermark")
                })
                .collect();
            eprintln!("socket log:\n{}", lines.join("\n"));
        }
    }

    async fn wait_until(what: &str, within: Duration, mut check: impl FnMut() -> bool) {
        let started = std::time::Instant::now();
        while !check() {
            assert!(started.elapsed() < within, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Wait for the intercepted delivery of a block carrying `needle`, and
    /// answer how long it took from the call.
    async fn wait_for_slack_echo(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::SeatUpdate>,
        needle: &str,
        within: Duration,
    ) -> Option<Duration> {
        let started = std::time::Instant::now();
        while started.elapsed() < within {
            while let Ok(frame) = rx.try_recv() {
                if let crate::protocol::SessionUpdate::SlackMessageAppended { prose, .. } =
                    std::sync::Arc::unwrap_or_clone(frame.update)
                    && prose.contains(needle)
                {
                    return Some(started.elapsed());
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        None
    }

    /// Layer-below live test: a real self-DM reaches the session over the
    /// Socket Mode connection with no sweep running, an edit and a delete
    /// reach it as their own notices, a DM posted while the socket is
    /// stopped is backfilled by the sweep, and a fresh socket resumes
    /// immediate delivery.
    ///
    /// Opt-in, because it needs a real workspace's user token and the app's
    /// app-level token. Absent either it skips, so the suite stays green
    /// without them:
    ///
    /// ```text
    /// SLACK_TEST_USER_TOKEN=xoxp-... SLACK_TEST_APP_TOKEN=xapp-... \
    ///     cargo nextest run -p forge-workspace slack_live_socket --no-capture
    /// ```
    #[tokio::test]
    async fn slack_live_socket_delivers_a_dm_immediately_and_the_sweep_backfills_a_gap() {
        let (Ok(user_token), Ok(app_token)) =
            (std::env::var("SLACK_TEST_USER_TOKEN"), std::env::var("SLACK_TEST_APP_TOKEN"))
        else {
            eprintln!(
                "skipping slack_live_socket: set SLACK_TEST_USER_TOKEN and SLACK_TEST_APP_TOKEN \
                 to run it against a real workspace"
            );
            return;
        };
        // The server's boot installs the process-wide crypto provider; a
        // test that builds TLS clients without booting it must do the same,
        // or the first handshake panics.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let logs = CapturedLogs::default();
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(logs.clone())
            .try_init();
        // A panic anywhere below must still leave the pump's own records on
        // screen: the transcript is where a live failure says why.
        let _dump = DumpLogsOnDrop(logs.clone());

        let http = reqwest::Client::builder().build().expect("an http client");
        let user = forge_tools::slack::SlackClient::new(http, user_token.clone());
        let own = user.auth_test().await.expect("the user token proves");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("the clock is past the epoch")
            .as_secs();

        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.slack = vec![SlackConfig {
            workspace: LIVE_WORKSPACE.to_owned(),
            token: user_token,
            app_token: Some(app_token.clone()),
            // The sweep must not be able to explain phase 1's delivery.
            poll_seconds: 3_600,
            dm_poll_seconds: 3_600,
            thread_idle_days: 14,
            stale_after_hours: 24,
        }];
        let (ws, mut update_rx) =
            Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub config's [[slack]] entries are well-formed");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        ws.slack.seed_user_id(LIVE_WORKSPACE, &own.user_id);
        ws.seed_test_project("live", LIVE_PROJECT_PATH);
        let mut sub = sub_for_conversation("live", None, "unused");
        sub.target = SlackSubscriptionTarget::DirectMessages;
        sub.workspace = LIVE_WORKSPACE.to_owned();
        ws.slack.add_slack_subscription(sub, true);

        ws.record_connected_session(LIVE_PROJECT_PATH, "live-lead", None);
        let orchestrator_key = SessionSlot::orchestrator("TestOrg", "live");
        let (handle, _agent_rx) = Workspace::testing_stub_handle();
        ws.pool.lock().insert(
            orchestrator_key.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::new(handle),
                account: forge_gateway::AccountKey("test".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "live-lead".to_owned(),
            },
        );
        ws.mark_session_connected_for_test(&orchestrator_key, "live-lead");
        ws.enable_test_dispatch_intercept();

        let host: Arc<dyn forge_tools::slack::SlackHost> =
            Arc::new(forge_tools::slack::SlackSubsystemHost::new(&ws.slack));
        let client = host
            .client(LIVE_WORKSPACE, forge_tools::slack::REQUEST_TIMEOUT)
            .expect("the configured workspace has a client");

        // Phase 1: the socket alone. The pumps are not running, so a
        // delivery here is the socket's.
        let socket = host
            .socket_api(LIVE_WORKSPACE, forge_tools::slack::REQUEST_TIMEOUT)
            .expect("the socket api builds")
            .expect("the entry names an app token");
        let (socket_tx, socket_rx) = tokio::sync::oneshot::channel();
        let socket_pump = tokio::spawn(forge_tools::slack::run_socket_pump(
            Arc::clone(&host),
            Arc::clone(&client),
            socket,
            LIVE_WORKSPACE.to_owned(),
            forge_tools::slack::RateLimitWindow::new(),
            socket_rx,
        ));
        wait_until("the socket hello", Duration::from_secs(20), || {
            logs.text().contains("slack_socket_hello")
        })
        .await;
        let first = format!("live socket {stamp} one");
        let posted =
            user.post_message(&own.user_id, &first, None).await.expect("the self-DM posts");
        let dm_channel = posted.channel.clone().unwrap_or_else(|| own.user_id.clone());
        let latency = wait_for_slack_echo(&mut update_rx, &first, Duration::from_secs(10))
            .await
            .expect("the DM reaches the session over the socket");
        println!(
            "socket delivery: {latency:?} from post return to session echo, channel {dm_channel}"
        );
        let _ = socket_tx.send(());
        let _ = socket_pump.await;

        // Phase 2: the socket is stopped and the sweep is the only path. The
        // conversation is watched by name for this phase with its cursor
        // seeded at phase 1's post, so the sweep reads exactly what arrived
        // after it; the DM class walks every DM in a real workspace and a
        // self-DM can sit far back in that queue. The entry's app_token is
        // cleared first so the pump starts no socket of its own.
        ws.slack.config_handle().write()[0].app_token = None;
        ws.slack.set_slack_watermark(LIVE_WORKSPACE, &dm_channel, &posted.ts);
        let mut named = sub_for_conversation("live", None, &dm_channel);
        named.workspace = LIVE_WORKSPACE.to_owned();
        ws.slack.add_slack_subscription(named, true);
        let (sweep_tx, sweep_rx) = tokio::sync::oneshot::channel();
        let sweep_pump = tokio::spawn(forge_tools::slack::run_workspace_pump(
            Arc::clone(&host),
            LIVE_WORKSPACE.to_owned(),
            1,
            3_600,
            0,
            sweep_rx,
        ));
        let second = format!("live socket {stamp} two");
        user.post_message(&own.user_id, &second, None).await.expect("the self-DM posts");
        let backfill = wait_for_slack_echo(&mut update_rx, &second, Duration::from_secs(30))
            .await
            .expect("the sweep backfills the DM posted while the socket was down");
        println!("sweep backfill: {backfill:?} with the socket stopped");
        assert_eq!(
            logs.text().matches("slack_socket_hello").count(),
            1,
            "no second socket connected while the sweep backfilled",
        );
        let _ = sweep_tx.send(());
        let _ = sweep_pump.await;

        // Phase 3: a fresh socket resumes immediate delivery.
        ws.slack.config_handle().write()[0].app_token = Some(app_token);
        let socket = host
            .socket_api(LIVE_WORKSPACE, forge_tools::slack::REQUEST_TIMEOUT)
            .expect("the socket api builds")
            .expect("the app token is restored");
        let (socket_tx, socket_rx) = tokio::sync::oneshot::channel();
        let socket_pump = tokio::spawn(forge_tools::slack::run_socket_pump(
            Arc::clone(&host),
            Arc::clone(&client),
            socket,
            LIVE_WORKSPACE.to_owned(),
            forge_tools::slack::RateLimitWindow::new(),
            socket_rx,
        ));
        wait_until("the second socket hello", Duration::from_secs(20), || {
            logs.text().matches("slack_socket_hello").count() >= 2
        })
        .await;
        let third = format!("live socket {stamp} three");
        let third_ts =
            user.post_message(&own.user_id, &third, None).await.expect("the self-DM posts").ts;
        let resumed = wait_for_slack_echo(&mut update_rx, &third, Duration::from_secs(10))
            .await
            .expect("the fresh socket resumes immediate delivery");
        println!("reconnect delivery: {resumed:?} from post return to session echo");

        // Phase 4: the events polling cannot see. The user edits and then
        // deletes their own message; each must reach the session as its own
        // notice on the same socket. A reaction by the user is skipped by
        // policy (the user's own actions are not news), so its live proof
        // belongs to another person's reaction, not this test's.
        let edited = format!("live socket {stamp} three (edited)");
        user.update_message(&dm_channel, &third_ts, &edited).await.expect("the self-DM edits");
        let edit_echo = wait_for_slack_echo(
            &mut update_rx,
            &format!("[ts {third_ts} edited"),
            Duration::from_secs(10),
        )
        .await
        .expect("the edit reaches the session over the socket");
        println!("edit delivery: {edit_echo:?} from chat.update to session echo");
        user.delete_message(&dm_channel, &third_ts).await.expect("the self-DM deletes");
        let delete_echo = wait_for_slack_echo(
            &mut update_rx,
            &format!("[ts {third_ts} deleted]"),
            Duration::from_secs(10),
        )
        .await
        .expect("the delete reaches the session over the socket");
        println!("delete delivery: {delete_echo:?} from chat.delete to session echo");
        let _ = socket_tx.send(());
        let _ = socket_pump.await;
    }
}
