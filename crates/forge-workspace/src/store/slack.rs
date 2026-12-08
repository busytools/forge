//! Slack subscription CRUD on the redb `slack_subscriptions` table.
//!
//! The whole [`SlackSubscription`] record is stored as serde-json keyed
//! by its uuid bytes, the shape `store::gotify` uses. It gets its own
//! table rather than sharing Gotify's: the two carry different record
//! shapes, so one table would decode the other's rows as garbage.

use anyhow::Context;
use forge_primitives::slack::{SlackSubscription, SlackThreadOwner, SlackThreadRecord};
use redb::{ReadableTable, TableDefinition};
use uuid::Uuid;

use super::Db;

const SUBS: TableDefinition<[u8; 16], &[u8]> = TableDefinition::new("slack_subscriptions");

/// Persist a subscription, replacing any prior record with the same id.
pub fn insert(db: &Db, sub: &SlackSubscription) -> anyhow::Result<()> {
    let value = serde_json::to_vec(sub).context("serialize subscription")?;
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(SUBS)?;
        table.insert(sub.id.as_bytes(), value.as_slice())?;
    }
    txn.commit()?;
    Ok(())
}

/// Every persisted subscription.
pub fn list(db: &Db) -> anyhow::Result<Vec<SlackSubscription>> {
    read_all(db)
}

/// Delete a subscription by id. Returns whether a record existed.
pub fn remove(db: &Db, id: Uuid) -> anyhow::Result<bool> {
    let txn = db.database().begin_write()?;
    let existed = {
        let mut table = txn.open_table(SUBS)?;
        table.remove(id.as_bytes())?.is_some()
    };
    txn.commit()?;
    Ok(existed)
}

fn read_all(db: &Db) -> anyhow::Result<Vec<SlackSubscription>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(SUBS) {
        Ok(t) => t,
        // A fresh database has no table until the first write; an absent
        // table is an empty list, not an error.
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in table.iter()? {
        let (id, value) = entry?;
        match serde_json::from_slice::<SlackSubscription>(value.value()) {
            Ok(sub) => out.push(sub),
            // One undecodable record (schema drift, a corrupt blob) must not
            // wipe the rest of the durable set - skip it and warn.
            Err(err) => tracing::warn!(
                target: "forge_workspace::store::slack",
                id = %Uuid::from_bytes(id.value()),
                error = %err,
                "skipping Slack subscription record that failed to decode",
            ),
        }
    }
    Ok(out)
}

/// Keyed by the workspace label and the conversation id, not by the
/// subscription: a conversation can be watched by more than one
/// subscription, and the cursor belongs to the conversation.
const WATERMARKS: TableDefinition<&str, &str> = TableDefinition::new("slack_watermarks");

/// `\u{0}` joins the pair. A Slack conversation id is alphanumeric and a
/// workspace label is a TOML string, so neither carries one.
fn watermark_key(workspace: &str, conversation: &str) -> String {
    format!("{workspace}\u{0}{conversation}")
}

/// The last `ts` delivered for a conversation in a workspace, or `None`
/// when that conversation has never been swept.
pub fn watermark(db: &Db, workspace: &str, conversation: &str) -> anyhow::Result<Option<String>> {
    let key = watermark_key(workspace, conversation);
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(WATERMARKS) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match table.get(key.as_str())? {
        Some(value) => Ok(Some(value.value().to_owned())),
        None => Ok(None),
    }
}

/// Record the last `ts` delivered for a conversation. Stored as the string
/// Slack sent it, never as a number.
pub fn set_watermark(db: &Db, workspace: &str, conversation: &str, ts: &str) -> anyhow::Result<()> {
    let key = watermark_key(workspace, conversation);
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(WATERMARKS)?;
        table.insert(key.as_str(), ts)?;
    }
    txn.commit()?;
    Ok(())
}

/// Remove a conversation's sweep cursor, the `__mentions__` stream
/// included. Returns whether one existed.
pub fn remove_watermark(db: &Db, workspace: &str, conversation: &str) -> anyhow::Result<bool> {
    let key = watermark_key(workspace, conversation);
    let txn = db.database().begin_write()?;
    let existed = {
        let mut table = txn.open_table(WATERMARKS)?;
        table.remove(key.as_str())?.is_some()
    };
    txn.commit()?;
    Ok(existed)
}

/// Mention hits already handed over, one JSON array of `(conversation, ts)`
/// per workspace. The overlap re-offers every hit inside it on every pass,
/// and the in-memory delivery memory starts empty after a restart, so this
/// durable set is what keeps a delivered mention from being dispatched
/// again. Only the newest entries are kept; anything older sits behind the
/// cursor's overlap and cannot be re-offered.
const MENTION_DELIVERED: TableDefinition<&str, &str> =
    TableDefinition::new("slack_mention_delivered");

/// How many delivered mention hits a workspace keeps. A burst wider than
/// this inside one overlap window would re-offer its oldest hits once; the
/// window is five minutes, so 256 is far past a real workspace's rate.
const MENTION_DELIVERED_KEEP: usize = 256;

/// One workspace's delivered-mention set, or an empty set when it never
/// wrote one. **An undecodable set is reported and healed, not silently
/// reset**: a decode failure starts the set fresh, which can re-offer a
/// hit the overlap still shows, and the operator should know why. The
/// reset set is persisted on the spot, or the value would stay unreadable
/// forever: the mention pass re-reads this set every fifteen seconds, and
/// its write path skips empty passes before touching the row.
fn decode_mention_set(value: &str) -> Result<Vec<(String, String)>, serde_json::Error> {
    serde_json::from_str(value)
}

pub fn mention_delivered(db: &Db, workspace: &str) -> anyhow::Result<Vec<(String, String)>> {
    let value = {
        let txn = db.database().begin_read()?;
        let table = match txn.open_table(MENTION_DELIVERED) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        table.get(workspace)?.map(|value| value.value().to_owned())
    };
    let Some(value) = value else { return Ok(Vec::new()) };
    match decode_mention_set(&value) {
        Ok(seen) => Ok(seen),
        Err(err) => {
            tracing::warn!(
                target: "forge_workspace::store::slack",
                event_name = "slack_mention_set_decode_failed",
                workspace,
                error = %err,
                "an undecodable delivered-mention set was reset",
            );
            let txn = db.database().begin_write()?;
            {
                let mut table = txn.open_table(MENTION_DELIVERED)?;
                table.insert(workspace, "[]")?;
            }
            txn.commit()?;
            Ok(Vec::new())
        }
    }
}

/// Record one mention hit as handed over, keeping the newest entries.
pub fn mark_mentions_delivered(
    db: &Db,
    workspace: &str,
    hits: &[(String, String)],
) -> anyhow::Result<()> {
    if hits.is_empty() {
        return Ok(());
    }
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(MENTION_DELIVERED)?;
        let mut seen = match table.get(workspace)? {
            Some(value) => decode_mention_set(value.value()).unwrap_or_default(),
            None => Vec::new(),
        };
        for (conversation, ts) in hits {
            if !seen.iter().any(|(held, held_ts)| held == conversation && held_ts == ts) {
                seen.push((conversation.clone(), ts.clone()));
            }
        }
        seen.sort_by(|a, b| a.1.cmp(&b.1));
        if seen.len() > MENTION_DELIVERED_KEEP {
            seen.drain(..seen.len() - MENTION_DELIVERED_KEEP);
        }
        let value = serde_json::to_string(&seen)?;
        table.insert(workspace, value.as_str())?;
    }
    txn.commit()?;
    Ok(())
}

/// Every conversation with a sweep cursor in one workspace, including the
/// `__mentions__` stream when present.
pub fn watermark_conversations(db: &Db, workspace: &str) -> anyhow::Result<Vec<String>> {
    let prefix = format!("{workspace}\u{0}");
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(WATERMARKS) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in table.iter()? {
        let (key, _) = entry?;
        if let Some(conversation) = key.value().strip_prefix(&prefix) {
            out.push(conversation.to_owned());
        }
    }
    Ok(out)
}

/// One followed thread per (workspace, conversation, parent) triple. The
/// value is JSON because the owner list rides beside the verbatim reply
/// cursor; a bare string would lose the owners.
const THREADS: TableDefinition<&str, &str> = TableDefinition::new("slack_threads");

/// A one-shot pause the listing read runs between its read pass and the
/// undecodable-row discard, armed only by the compare-and-delete test: the
/// closure may write to the same store (a follow re-creating the row) and
/// prove the discard leaves a row that now decodes alone.
#[cfg(any(test, feature = "testing"))]
type ThreadDiscardPause = parking_lot::Mutex<Option<Box<dyn FnOnce(&Db) + Send>>>;

#[cfg(any(test, feature = "testing"))]
static THREAD_DISCARD_PAUSE: std::sync::OnceLock<ThreadDiscardPause> = std::sync::OnceLock::new();

#[cfg(any(test, feature = "testing"))]
fn thread_discard_pause() -> &'static ThreadDiscardPause {
    THREAD_DISCARD_PAUSE.get_or_init(|| parking_lot::Mutex::new(None))
}

/// Arm a pause the listing runs once between its read and the discard.
#[cfg(test)]
pub(crate) fn pause_thread_discard_for_test(pause: impl FnOnce(&Db) + Send + 'static) {
    *thread_discard_pause().lock() = Some(Box::new(pause));
}

#[cfg(any(test, feature = "testing"))]
fn run_thread_discard_pause(db: &Db) {
    if let Some(pause) = thread_discard_pause().lock().take() {
        pause(db);
    }
}

/// A one-shot pause the single-row read runs between its read and the
/// compare-and-delete discard, armed only by the tests that race it: the
/// closure may write to the same store (re-create the row, or delete it).
#[cfg(any(test, feature = "testing"))]
type ThreadSingleDiscardPause = parking_lot::Mutex<Option<Box<dyn FnOnce(&Db) + Send>>>;

#[cfg(any(test, feature = "testing"))]
static THREAD_SINGLE_DISCARD_PAUSE: std::sync::OnceLock<ThreadSingleDiscardPause> =
    std::sync::OnceLock::new();

#[cfg(any(test, feature = "testing"))]
fn thread_single_discard_pause() -> &'static ThreadSingleDiscardPause {
    THREAD_SINGLE_DISCARD_PAUSE.get_or_init(|| parking_lot::Mutex::new(None))
}

/// Arm a pause the single-row read runs once between its read and the
/// discard.
#[cfg(test)]
pub(crate) fn pause_thread_single_discard_for_test(pause: impl FnOnce(&Db) + Send + 'static) {
    *thread_single_discard_pause().lock() = Some(Box::new(pause));
}

#[cfg(any(test, feature = "testing"))]
fn run_thread_single_discard_pause(db: &Db) {
    if let Some(pause) = thread_single_discard_pause().lock().take() {
        pause(db);
    }
}

/// `\u{0}` joins the triple; none of its parts can carry one.
fn thread_key(workspace: &str, conversation: &str, parent_ts: &str) -> String {
    format!("{workspace}\u{0}{conversation}\u{0}{parent_ts}")
}

/// One thread's record, or `None` when that thread is not followed.
///
/// **An undecodable row reads as absent: its bytes are quarantined and the
/// row deleted.** A row the old dev shape left behind cannot be updated in
/// place - every writer decodes it first - so a skip would keep it
/// invisible for ever. Reading `None` lets the caller's guarded update
/// create the row afresh, the discard takes its high-waters with it so
/// nothing the broken row held is inherited, and the raw bytes stay
/// recoverable in the quarantine table.
pub fn thread(
    db: &Db,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
) -> anyhow::Result<Option<SlackThreadRecord>> {
    let key = thread_key(workspace, conversation, parent_ts);
    let stored = {
        let txn = db.database().begin_read()?;
        let table = match txn.open_table(THREADS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        table.get(key.as_str())?.map(|value| value.value().to_owned())
    };
    let Some(bytes) = stored else { return Ok(None) };
    match serde_json::from_str::<SlackThreadRecord>(&bytes) {
        Ok(record) => Ok(Some(record)),
        Err(_) => {
            #[cfg(any(test, feature = "testing"))]
            run_thread_single_discard_pause(db);
            match discard_one_undecodable_thread(db, workspace, conversation, parent_ts)? {
                UndecodableRead::Discarded => {
                    warn_discarded_threads(workspace, Some(conversation), 1);
                    Ok(None)
                }
                UndecodableRead::Healthy(record) => Ok(Some(record)),
                UndecodableRead::Absent => Ok(None),
            }
        }
    }
}

/// Store one thread's record, replacing any prior row for the triple.
pub fn set_thread(
    db: &Db,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
    record: &SlackThreadRecord,
) -> anyhow::Result<()> {
    let key = thread_key(workspace, conversation, parent_ts);
    let value = serde_json::to_string(record)?;
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(THREADS)?;
        table.insert(key.as_str(), value.as_str())?;
    }
    txn.commit()?;
    Ok(())
}

/// Every followed thread of one conversation, as (parent ts, record).
///
/// **This is a healing read, not a query-only one.** An undecodable row is
/// quarantined and deleted in one transaction (never skipped for ever: the
/// sweep would re-list a row it can never read every pass), one summary
/// warn names the count, and the next follow re-anchors the thread from its
/// own history.
pub fn threads_for(
    db: &Db,
    workspace: &str,
    conversation: &str,
) -> anyhow::Result<Vec<(String, SlackThreadRecord)>> {
    let prefix = format!("{workspace}\u{0}{conversation}\u{0}");
    let mut out = Vec::new();
    let mut undecodable: Vec<(String, String)> = Vec::new();
    {
        let txn = db.database().begin_read()?;
        let table = match txn.open_table(THREADS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Some(parent_ts) = key.value().strip_prefix(&prefix) else { continue };
            match serde_json::from_str::<SlackThreadRecord>(value.value()) {
                Ok(record) => out.push((parent_ts.to_owned(), record)),
                Err(_) => undecodable.push((conversation.to_owned(), parent_ts.to_owned())),
            }
        }
    }
    #[cfg(any(test, feature = "testing"))]
    run_thread_discard_pause(db);
    let discarded = discard_undecodable_threads(db, workspace, &undecodable)?;
    if discarded > 0 {
        warn_discarded_threads(workspace, Some(conversation), discarded);
    }
    Ok(out)
}

/// Every followed thread of one workspace, across its conversations, as
/// (conversation, parent ts, record). Backs removal-time pruning. A healing
/// read like [`threads_for`]: an undecodable row is quarantined and deleted
/// here too, in the same single transaction, with one summary warn.
pub fn threads_for_workspace(
    db: &Db,
    workspace: &str,
) -> anyhow::Result<Vec<(String, String, SlackThreadRecord)>> {
    let prefix = format!("{workspace}\u{0}");
    let mut out = Vec::new();
    let mut undecodable: Vec<(String, String)> = Vec::new();
    {
        let txn = db.database().begin_read()?;
        let table = match txn.open_table(THREADS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Some(rest) = key.value().strip_prefix(&prefix) else { continue };
            let Some((conversation, parent_ts)) = rest.split_once('\u{0}') else { continue };
            match serde_json::from_str::<SlackThreadRecord>(value.value()) {
                Ok(record) => out.push((conversation.to_owned(), parent_ts.to_owned(), record)),
                Err(_) => undecodable.push((conversation.to_owned(), parent_ts.to_owned())),
            }
        }
    }
    let discarded = discard_undecodable_threads(db, workspace, &undecodable)?;
    if discarded > 0 {
        warn_discarded_threads(workspace, None, discarded);
    }
    Ok(out)
}

/// Delete one thread row. Returns whether a row existed. **The thread's
/// per-destination delivery high-waters go with it**: a row re-followed
/// under the same parent starts from its new seed, and a stale high-water
/// would then suppress the very replies the seed was chosen to deliver.
pub fn remove_thread(
    db: &Db,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
) -> anyhow::Result<bool> {
    let key = thread_key(workspace, conversation, parent_ts);
    let txn = db.database().begin_write()?;
    let existed = {
        let mut table = txn.open_table(THREADS)?;
        table.remove(key.as_str())?.is_some()
    };
    remove_thread_traces(&txn, workspace, conversation, parent_ts)?;
    txn.commit()?;
    Ok(existed)
}

/// Warn, once per read pass, that undecodable thread rows were quarantined
/// and deleted. **The line names the count, not each row**: a store full of
/// them would otherwise warn per row on every pass, and the rows' bytes are
/// kept in the quarantine table under their own thread keys for the reader
/// who needs them.
fn warn_discarded_threads(workspace: &str, conversation: Option<&str>, discarded: usize) {
    tracing::warn!(
        target: "forge_workspace::store::slack",
        event_name = "slack_thread_records_quarantined",
        workspace,
        ?conversation,
        discarded,
        "quarantined undecodable Slack thread records and deleted their rows; the next follow \
         re-anchors each thread",
    );
}

/// Delete the traces a thread row's removal must take with it: the
/// per-destination high-waters and the reply page mark. Shared by
/// [`remove_thread`] and the undecodable-row discard, so a re-created row
/// never inherits a position from the row it replaced.
fn remove_thread_traces(
    txn: &redb::WriteTransaction,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
) -> anyhow::Result<()> {
    let prefix = delivery_prefix(workspace, conversation, parent_ts);
    {
        // **A failed iteration aborts the whole removal.** Taking only the
        // keys that read cleanly and committing anyway would leave the
        // high-waters behind a row that no longer exists, and a re-followed
        // thread would inherit them and suppress the replies its new seed
        // was chosen to deliver. The caller's prune warn reports the error.
        // No test drives this arm: redb's range iterator offers no
        // deterministic way to make one entry fail, so the `?` is exercised
        // by construction rather than by a fixture.
        let mut deliveries = txn.open_table(THREAD_DELIVERIES)?;
        let mut stale: Vec<String> = Vec::new();
        for entry in deliveries.range(prefix.as_str()..)? {
            let (key, _) = entry?;
            if !key.value().starts_with(&prefix) {
                break;
            }
            stale.push(key.value().to_owned());
        }
        for key in stale {
            deliveries.remove(key.as_str())?;
        }
    }
    {
        // A reply page cursor belongs to the row: left behind, a re-followed
        // thread would resume at a page of a thread that no longer exists.
        let mut marks = txn.open_table(SWEEP_MARKS)?;
        marks.remove(reply_key(workspace, conversation, parent_ts).as_str())?;
    }
    Ok(())
}

/// Quarantine one undecodable row inside a caller's transaction, then
/// delete it with its traces. **The raw bytes go to the quarantine table
/// first**: the live row must go so the next follow can re-create it, but a
/// downgrade or a newer-shape row is then recoverable from the quarantine
/// rather than destroyed with the row. The write paths that meet such a row
/// cannot call [`remove_thread`] - they already hold the one write
/// transaction - so this is the same deletion in their transaction.
fn quarantine_and_remove_thread_in_txn(
    txn: &redb::WriteTransaction,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
    bytes: &str,
) -> anyhow::Result<()> {
    let key = thread_key(workspace, conversation, parent_ts);
    txn.open_table(THREAD_QUARANTINE)?.insert(key.as_str(), bytes)?;
    txn.open_table(THREADS)?.remove(key.as_str())?;
    remove_thread_traces(txn, workspace, conversation, parent_ts)
}

/// Quarantine and delete the rows a read found undecodable, in ONE write
/// transaction.
///
/// Each row is re-read inside the transaction and acted on only if its
/// bytes STILL fail to decode: a follow that re-created the row since the
/// read is left alone, so no future lock narrowing can delete a row a
/// follow just wrote (a compare-and-delete). One transaction for the batch
/// keeps the heal to one commit rather than an fsync per row. Returns how
/// many rows were discarded.
fn discard_undecodable_threads(
    db: &Db,
    workspace: &str,
    entries: &[(String, String)],
) -> anyhow::Result<usize> {
    if entries.is_empty() {
        return Ok(0);
    }
    let txn = db.database().begin_write()?;
    let mut discarded = 0usize;
    for (conversation, parent_ts) in entries {
        let key = thread_key(workspace, conversation, parent_ts);
        let stored = {
            let threads = txn.open_table(THREADS)?;
            threads.get(key.as_str())?.map(|value| value.value().to_owned())
        };
        let Some(bytes) = stored else { continue };
        if serde_json::from_str::<SlackThreadRecord>(&bytes).is_ok() {
            continue;
        }
        quarantine_and_remove_thread_in_txn(&txn, workspace, conversation, parent_ts, &bytes)?;
        discarded += 1;
    }
    txn.commit()?;
    Ok(discarded)
}

/// What one single-row read's compare-and-delete found inside its
/// transaction.
enum UndecodableRead {
    /// The bytes still failed to decode: quarantined and deleted.
    Discarded,
    /// A writer replaced the row with a decodable one since the read.
    Healthy(SlackThreadRecord),
    /// The row was already gone.
    Absent,
}

/// Quarantine and delete one row a read found undecodable. Opens its own
/// transaction and re-reads first: if a follow re-created the row since the
/// read, the fresh record comes back untouched and nothing is written.
fn discard_one_undecodable_thread(
    db: &Db,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
) -> anyhow::Result<UndecodableRead> {
    let key = thread_key(workspace, conversation, parent_ts);
    let txn = db.database().begin_write()?;
    let stored = {
        let threads = txn.open_table(THREADS)?;
        threads.get(key.as_str())?.map(|value| value.value().to_owned())
    };
    let Some(bytes) = stored else { return Ok(UndecodableRead::Absent) };
    if let Ok(record) = serde_json::from_str::<SlackThreadRecord>(&bytes) {
        // Lost the race to a follow: nothing is written and the transaction
        // is dropped uncommitted.
        return Ok(UndecodableRead::Healthy(record));
    }
    quarantine_and_remove_thread_in_txn(&txn, workspace, conversation, parent_ts, &bytes)?;
    txn.commit()?;
    Ok(UndecodableRead::Discarded)
}

/// What one thread write that carries a generation guard did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadWrite {
    /// The value advanced (or the page cursor landed) and committed.
    Written,
    /// Nothing was written: no row, another row's generation, or a value
    /// that did not move.
    Unchanged,
    /// The row no longer decoded: its bytes are quarantined and the row is
    /// deleted, and that deletion is committed.
    Discarded,
}

/// The newest reply each destination was handed, per (thread, owner). The
/// reply cursor is shared by the thread's destinations and must hold when a
/// hand-off fails for one of them, so the cursor alone cannot say what a
/// given destination already received; a revisit after the in-memory
/// delivery memory lapses would otherwise re-deliver to everyone who did get
/// it. Durable with the thread row, and removed with it.
const THREAD_DELIVERIES: TableDefinition<&str, &str> =
    TableDefinition::new("slack_thread_deliveries");

/// Thread rows whose stored bytes no longer decode, keyed like the live
/// row and holding the bytes exactly as they were found. **The live row is
/// deleted so the next follow re-creates the thread; the quarantine keeps
/// the old bytes recoverable rather than destroying them with the row** -
/// an install downgraded to the older shape can read them back out, which a
/// silent deletion would make impossible.
const THREAD_QUARANTINE: TableDefinition<&str, &str> =
    TableDefinition::new("slack_thread_quarantine");

fn delivery_prefix(workspace: &str, conversation: &str, parent_ts: &str) -> String {
    format!("{workspace}\u{0}{conversation}\u{0}{parent_ts}\u{0}")
}

/// One destination's key under a thread's prefix. The role carries a
/// one-character presence tag, so `None` and a role spelled as the empty
/// string cannot collide.
fn delivery_key(prefix: &str, owner: &SlackThreadOwner) -> String {
    let role = match owner.team_role.as_deref() {
        Some(role) => format!("1{role}"),
        None => "0".to_owned(),
    };
    format!("{prefix}{}\u{0}{role}", owner.project)
}

/// The newest reply of a thread already handed to `owner`, or `None` when it
/// never was.
pub fn thread_delivery(
    db: &Db,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
    owner: &SlackThreadOwner,
) -> anyhow::Result<Option<String>> {
    let key = delivery_key(&delivery_prefix(workspace, conversation, parent_ts), owner);
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(THREAD_DELIVERIES) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    Ok(table.get(key.as_str())?.map(|value| value.value().to_owned()))
}

/// Record that `owner` was handed the thread's replies through `ts`. The
/// value only moves forward: an edit handed later can carry an older stamp,
/// and it must not lower what the destination has seen.
///
/// Returns [`ThreadWrite`]: `Written` when the high-water advanced and
/// committed, `Unchanged` for the no-row, other-generation and
/// unchanged-high-water arms (which commit nothing), and `Discarded` when
/// the row no longer decoded - its bytes are quarantined, the row deleted,
/// and that deletion committed.
pub fn set_thread_delivery(
    db: &Db,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
    owner: &SlackThreadOwner,
    ts: &str,
    generation: u64,
) -> anyhow::Result<ThreadWrite> {
    let key = delivery_key(&delivery_prefix(workspace, conversation, parent_ts), owner);
    let thread_key = thread_key(workspace, conversation, parent_ts);
    let txn = db.database().begin_write()?;
    let wrote = {
        // **The high-water follows the row the walk listed.** `remove_thread`
        // deletes a thread's high-waters in its own transaction; a write
        // racing it (a delivery whose row was just pruned) would otherwise
        // leave an orphan high-water behind a thread that no longer exists,
        // and a re-followed thread - a fresh generation under the same key -
        // would inherit a position this walk never read.
        let threads = txn.open_table(THREADS)?;
        let row = threads.get(thread_key.as_str())?.map(|value| value.value().to_owned());
        drop(threads);
        let Some(bytes) = row else { return Ok(ThreadWrite::Unchanged) };
        if let Ok(record) = serde_json::from_str::<SlackThreadRecord>(&bytes) {
            if record.generation != generation {
                return Ok(ThreadWrite::Unchanged);
            }
            let mut table = txn.open_table(THREAD_DELIVERIES)?;
            let current = table.get(key.as_str())?.map(|value| value.value().to_owned());
            if current.as_deref().is_some_and(|current| ts <= current) {
                // **An unchanged high-water is not a write.** Every hand-off
                // re-records the block's newest ts, so a thread delivering
                // nothing new would pay a redb commit per owner per pass for
                // a value already stored.
                return Ok(ThreadWrite::Unchanged);
            }
            table.insert(key.as_str(), ts)?;
            ThreadWrite::Written
        } else {
            // **An undecodable row is quarantined and discarded here too**,
            // not read as "no row" and left to be met by every delivery for
            // ever: the quarantine keeps the bytes, the deletion commits
            // below, and the next follow re-creates the thread.
            quarantine_and_remove_thread_in_txn(&txn, workspace, conversation, parent_ts, &bytes)?;
            ThreadWrite::Discarded
        }
    };
    txn.commit()?;
    Ok(wrote)
}

/// Where each scope's sweep resumes: the conversation a throttled pass
/// stopped at, and the followed thread its replies slice stopped before.
/// Persisted rather than in memory, because a restart that lost it starts
/// at the head of the listing again and the same tail starves.
///
/// Keyed `workspace\0scope\0kind`, the kind naming which of the two marks
/// it is. A mark that is absent means the last pass finished cleanly and
/// the next starts at the head.
const SWEEP_MARKS: TableDefinition<&str, &str> = TableDefinition::new("slack_sweep_marks");

/// `\u{0}` joins the pair. A workspace label is a TOML string and a scope is
/// forge's own word, so neither carries one. **The kind is the function's,
/// not the caller's**: two functions per kind, so a swap cannot silently
/// read one mark under the other's key and degrade to "no mark".
fn sweep_mark_key(workspace: &str, scope: &str) -> String {
    format!("{workspace}\u{0}{scope}\u{0}conversation")
}

fn thread_mark_key(workspace: &str, scope: &str) -> String {
    format!("{workspace}\u{0}{scope}\u{0}thread")
}

/// The mark a pass stopped on in `scope`, or `None` when it finished.
pub fn sweep_resume(db: &Db, workspace: &str, scope: &str) -> anyhow::Result<Option<String>> {
    read_mark(db, &sweep_mark_key(workspace, scope))
}

/// Record the mark a pass stopped on, or clear it with `None`.
pub fn set_sweep_resume(
    db: &Db,
    workspace: &str,
    scope: &str,
    conversation: Option<&str>,
) -> anyhow::Result<()> {
    write_mark(db, &sweep_mark_key(workspace, scope), conversation)
}

/// The followed thread a pass's replies slice stopped before, or `None` when
/// the slice reached the end of the set.
pub fn thread_resume(db: &Db, workspace: &str, scope: &str) -> anyhow::Result<Option<String>> {
    read_mark(db, &thread_mark_key(workspace, scope))
}

/// Record the followed thread a pass's replies slice stopped before, or clear
/// it with `None`.
pub fn set_thread_resume(
    db: &Db,
    workspace: &str,
    scope: &str,
    position: Option<&str>,
) -> anyhow::Result<()> {
    write_mark(db, &thread_mark_key(workspace, scope), position)
}

/// Clear a scope's thread resume mark only while it still names
/// `conversation`, in one transaction. A read-then-clear pair raced the
/// pump's own `set_thread_resume`: a mark a pass had just written for
/// another conversation could land between the two calls and be erased,
/// sending that pass back to the head of the walked set. Returns whether
/// the mark named the conversation and was cleared.
pub fn clear_thread_resume_if_names(
    db: &Db,
    workspace: &str,
    scope: &str,
    conversation: &str,
) -> anyhow::Result<bool> {
    let key = thread_mark_key(workspace, scope);
    let txn = db.database().begin_write()?;
    let cleared = {
        let mut table = txn.open_table(SWEEP_MARKS)?;
        let names = match table.get(key.as_str())? {
            Some(value) => {
                value.value().split_once('\u{0}').is_some_and(|(marked, _)| marked == conversation)
            }
            None => false,
        };
        if names {
            table.remove(key.as_str())?;
        }
        names
    };
    txn.commit()?;
    Ok(cleared)
}

/// When a scope's previous pass started, as a Slack `ts`, keyed
/// `workspace\0scope\0instant` in the same table. The first-sight DM seed
/// reads it: the pass instant is the boundary between "existed before the
/// last pass" and "was created while forge was down", and neither `now`
/// minus an interval nor a process-local clock answers that after a
/// restart.
pub fn sweep_instant(db: &Db, workspace: &str, scope: &str) -> anyhow::Result<Option<String>> {
    read_mark(db, &format!("{workspace}\u{0}{scope}\u{0}instant"))
}

/// Record the instant a scope's pass started.
pub fn set_sweep_instant(
    db: &Db,
    workspace: &str,
    scope: &str,
    instant: &str,
) -> anyhow::Result<()> {
    write_mark(db, &format!("{workspace}\u{0}{scope}\u{0}instant"), Some(instant))
}

/// The page cursor one conversation's history walk stopped at, keyed under
/// its own `history` prefix so a conversation id can never read a scope's
/// mark. Persisted so a backlog wider than a pass's slice progresses instead
/// of re-reading the same leading page every pass.
pub fn history_resume(
    db: &Db,
    workspace: &str,
    conversation: &str,
) -> anyhow::Result<Option<String>> {
    read_mark(db, &format!("history\u{0}{workspace}\u{0}{conversation}"))
}

/// Record a history walk's page cursor, or clear it with `None` when the
/// walk completed.
pub fn set_history_resume(
    db: &Db,
    workspace: &str,
    conversation: &str,
    cursor: Option<&str>,
) -> anyhow::Result<()> {
    write_mark(db, &format!("history\u{0}{workspace}\u{0}{conversation}"), cursor)
}

/// The page cursor one THREAD's reply walk stopped at, keyed under its own
/// `reply` prefix with the parent in the key. A thread wider than a pass's
/// slice either resumes here or re-reads its first page on every pass and
/// never completes - and a walk that never completes pins the threads
/// behind it.
pub fn reply_resume(
    db: &Db,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
) -> anyhow::Result<Option<String>> {
    read_mark(db, &reply_key(workspace, conversation, parent_ts))
}

/// Record a reply walk's page cursor, or clear it with `None` when the walk
/// completed. **The cursor follows the row.** A write racing a prune (a
/// read whose thread was just dropped) would otherwise leave an orphan
/// page cursor behind a thread that no longer exists, and a re-followed
/// thread would start from a page nobody read.
///
/// Returns [`ThreadWrite`]: `Written` when the mark landed and committed,
/// `Unchanged` for the no-row and other-generation arms (which commit
/// nothing), and `Discarded` when the row no longer decoded - its bytes are
/// quarantined, the row deleted, and that deletion committed.
pub fn set_reply_resume(
    db: &Db,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
    cursor: Option<&str>,
    generation: u64,
) -> anyhow::Result<ThreadWrite> {
    let key = reply_key(workspace, conversation, parent_ts);
    let thread = thread_key(workspace, conversation, parent_ts);
    let txn = db.database().begin_write()?;
    let wrote = {
        // **The write belongs to the row the walk listed.** A row pruned and
        // re-created under the same key is a different thread with a new
        // generation, and the old walk's page would start the new row's
        // first whole read mid-thread. A row written before generations
        // existed reads as zero, which matches only a zero caller.
        let threads = txn.open_table(THREADS)?;
        let row = threads.get(thread.as_str())?.map(|value| value.value().to_owned());
        drop(threads);
        let Some(bytes) = row else { return Ok(ThreadWrite::Unchanged) };
        match serde_json::from_str::<SlackThreadRecord>(&bytes) {
            Ok(record) if record.generation == generation => {
                write_mark_txn(&txn, &key, cursor)?;
                ThreadWrite::Written
            }
            Ok(_) => return Ok(ThreadWrite::Unchanged),
            Err(_) => {
                // **An undecodable row is quarantined and discarded here
                // too**, so the walk that met it is the last to see it: the
                // quarantine keeps the bytes, the deletion commits below,
                // and the next follow re-creates the thread.
                quarantine_and_remove_thread_in_txn(
                    &txn,
                    workspace,
                    conversation,
                    parent_ts,
                    &bytes,
                )?;
                ThreadWrite::Discarded
            }
        }
    };
    txn.commit()?;
    Ok(wrote)
}

fn reply_key(workspace: &str, conversation: &str, parent_ts: &str) -> String {
    format!("reply\u{0}{workspace}\u{0}{conversation}\u{0}{parent_ts}")
}

fn read_mark(db: &Db, key: &str) -> anyhow::Result<Option<String>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(SWEEP_MARKS) {
        Ok(t) => t,
        // A fresh database has no table until the first write; an absent
        // table is no mark, not an error.
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match table.get(key)? {
        Some(value) => Ok(Some(value.value().to_owned())),
        None => Ok(None),
    }
}

fn write_mark(db: &Db, key: &str, value: Option<&str>) -> anyhow::Result<()> {
    let txn = db.database().begin_write()?;
    write_mark_txn(&txn, key, value)?;
    txn.commit()?;
    Ok(())
}

fn write_mark_txn(
    txn: &redb::WriteTransaction,
    key: &str,
    value: Option<&str>,
) -> anyhow::Result<()> {
    let mut table = txn.open_table(SWEEP_MARKS)?;
    match value {
        Some(value) => {
            table.insert(key, value)?;
        }
        None => {
            table.remove(key)?;
        }
    }
    Ok(())
}

/// The newest messages forge posted itself, keyed
/// `workspace\0conversation\0ts` and stamped with the seconds it was
/// recorded. The sweep refuses a message whose ts is here, because forge
/// posts as the user and the author can no longer tell them apart.
const OWN_POSTS: TableDefinition<&str, u64> = TableDefinition::new("slack_own_posts");

/// The session that recorded each own post, keyed like [`OWN_POSTS`] and
/// carrying a JSON `SlackThreadOwner`. A row of its own rather than a field
/// on the ledger's value: redb records a table's type names and refuses to
/// open one under a different definition, so widening `OWN_POSTS` past
/// `u64` would fail every existing state database at its first read. A
/// missing entry is an old row and keeps the old rule - suppress for every
/// session.
const OWN_POST_OWNERS: TableDefinition<&str, &[u8]> = TableDefinition::new("slack_own_post_owners");

/// A conversation's newest own posts kept, and the age past which a row is
/// dropped. Both are applied when that conversation records its next post,
/// so a conversation that never posts again keeps what it had. A pruned row
/// costs at most one self-delivery, the same cost as a lost ledger.
const OWN_POST_KEEP: usize = 200;
const OWN_POST_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

fn own_post_prefix(workspace: &str, conversation: &str) -> String {
    format!("{workspace}\u{0}{conversation}\u{0}")
}

fn own_post_key(workspace: &str, conversation: &str, ts: &str) -> String {
    format!("{workspace}\u{0}{conversation}\u{0}{ts}")
}

/// Whether forge posted this message, and whether it was this session that
/// posted it. A row recorded with no owner - an old row, or a caller whose
/// owner did not resolve - suppresses for every session, which is the
/// behaviour rows had before the owner was recorded.
pub fn own_post_by(
    db: &Db,
    workspace: &str,
    conversation: &str,
    ts: &str,
    owner: Option<&SlackThreadOwner>,
) -> anyhow::Result<bool> {
    let key = own_post_key(workspace, conversation, ts);
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(OWN_POSTS) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if table.get(key.as_str())?.is_none() {
        return Ok(false);
    }
    let owners = match txn.open_table(OWN_POST_OWNERS) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(true),
        Err(e) => return Err(e.into()),
    };
    let Some(stored) = owners.get(key.as_str())? else {
        // The row predates owners: today's rule, refused for everyone.
        return Ok(true);
    };
    let stored: SlackThreadOwner = serde_json::from_slice(stored.value())?;
    Ok(owner == Some(&stored))
}

/// Whether forge posted this message at all, whoever posted it. The mention
/// sweep's guard: a mention in forge's own words must not pull a seat into
/// the conversation it came from.
pub fn own_post_any(
    db: &Db,
    workspace: &str,
    conversation: &str,
    ts: &str,
) -> anyhow::Result<bool> {
    let key = own_post_key(workspace, conversation, ts);
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(OWN_POSTS) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    Ok(table.get(key.as_str())?.is_some())
}

/// Record a message forge posted at `now` for `owner`, pruning the
/// conversation's rows past either bound and the owner entries with them.
pub fn record_own_post(
    db: &Db,
    workspace: &str,
    conversation: &str,
    ts: &str,
    now: u64,
    owner: Option<&SlackThreadOwner>,
) -> anyhow::Result<()> {
    let prefix = own_post_prefix(workspace, conversation);
    let key = own_post_key(workspace, conversation, ts);
    let encoded = owner.map(serde_json::to_vec).transpose()?;
    let cutoff = now.saturating_sub(OWN_POST_MAX_AGE_SECS);
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(OWN_POSTS)?;
        let mut owners = txn.open_table(OWN_POST_OWNERS)?;
        let mut kept: Vec<String> = Vec::new();
        let mut expired: Vec<String> = Vec::new();
        // This conversation's rows only, and only until the prefix ends:
        // the table holds every conversation's posts.
        for entry in table.range(prefix.as_str()..)? {
            let (stored, recorded) = entry?;
            let stored = stored.value();
            if !stored.starts_with(&prefix) {
                break;
            }
            // Re-recording a ts - an edit, a share read again - refreshes
            // its row; counting it here would prune a live row each time.
            if stored == key.as_str() {
                continue;
            }
            if recorded.value() < cutoff {
                expired.push(stored.to_owned());
            } else {
                kept.push(stored.to_owned());
            }
        }
        for stored in expired {
            table.remove(stored.as_str())?;
            owners.remove(stored.as_str())?;
        }
        // Keys are the timestamps, so the vector is oldest first.
        let excess = kept.len().saturating_add(1).saturating_sub(OWN_POST_KEEP);
        for stored in kept.drain(..excess) {
            table.remove(stored.as_str())?;
            owners.remove(stored.as_str())?;
        }
        table.insert(key.as_str(), now)?;
        match encoded {
            Some(encoded) => {
                owners.insert(key.as_str(), encoded.as_slice())?;
            }
            None => {
                owners.remove(key.as_str())?;
            }
        }
    }
    txn.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Db;
    use forge_primitives::slack::{
        SlackSubscriptionTarget, SlackThreadOwner, SlackThreadRecord, SlackWatchMode,
    };
    use tempfile::tempdir;
    fn sub(project: &str) -> SlackSubscription {
        SlackSubscription {
            id: Uuid::new_v4(),
            workspace: "acme".to_owned(),
            project: project.to_owned(),
            team_role: None,
            target: SlackSubscriptionTarget::DirectMessages,
            created_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn subscription_store_round_trip() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        let s1 = sub("p1");
        let s2 = sub("p2");
        insert(&db, &s1).expect("insert s1");
        insert(&db, &s2).expect("insert s2");
        assert_eq!(list(&db).expect("list").len(), 2);

        assert!(remove(&db, s1.id).expect("remove"));
        let left = list(&db).expect("list");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, s2.id);
    }

    #[test]
    fn an_absent_table_reads_as_empty_rather_than_erroring() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        assert!(list(&db).expect("a fresh database has no table yet").is_empty());
    }

    #[test]
    fn a_record_round_trips_with_the_mention_target() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let mut s = sub("p1");
        s.target = SlackSubscriptionTarget::Mentions;
        insert(&db, &s).expect("insert");
        assert_eq!(list(&db).expect("list")[0].target, SlackSubscriptionTarget::Mentions);
    }

    #[test]
    fn a_watermark_round_trips_as_the_string_slack_sent() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        // Trailing zeros and a microsecond fraction: a value that has been
        // through an f64 comes back as "1700000000.0001" and silently moves
        // the cursor, so pin the exact text.
        let ts = "1700000000.000100";
        set_watermark(&db, "acme", "C1", ts).expect("set");
        assert_eq!(
            watermark(&db, "acme", "C1").expect("get"),
            Some(ts.to_owned()),
            "the ts must survive verbatim, never as a number",
        );
    }

    #[test]
    fn an_unset_watermark_reads_as_none() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        assert_eq!(
            watermark(&db, "acme", "C1").expect("a fresh database has no table yet"),
            None,
            "a conversation never swept has no cursor, which is not an error",
        );
    }

    #[test]
    fn a_watermark_is_scoped_to_its_workspace_and_conversation() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        set_watermark(&db, "acme", "C1", "100.000001").expect("set acme/C1");
        set_watermark(&db, "acme", "C2", "200.000002").expect("set acme/C2");
        set_watermark(&db, "beta", "C1", "300.000003").expect("set beta/C1");

        assert_eq!(watermark(&db, "acme", "C1").expect("get"), Some("100.000001".to_owned()));
        assert_eq!(watermark(&db, "acme", "C2").expect("get"), Some("200.000002".to_owned()));
        assert_eq!(
            watermark(&db, "beta", "C1").expect("get"),
            Some("300.000003".to_owned()),
            "the same conversation id in another workspace keeps its own cursor",
        );
        assert_eq!(watermark(&db, "beta", "C2").expect("get"), None);
    }

    #[test]
    fn a_conversation_subscription_keeps_its_mode() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let mut s = sub("p1");
        s.team_role = Some("tester".to_owned());
        s.target = SlackSubscriptionTarget::Conversation {
            id: "C1".to_owned(),
            name: Some("alex-test".to_owned()),
            mode: SlackWatchMode::MentionsOnly,
        };
        insert(&db, &s).expect("insert");
        let back = list(&db).expect("list");
        assert_eq!(back[0].target, s.target);
        assert_eq!(back[0].team_role.as_deref(), Some("tester"));
    }

    fn thread_record(cursor: &str, owners: &[(&str, Option<&str>)]) -> SlackThreadRecord {
        SlackThreadRecord {
            cursor: cursor.to_owned(),
            generation: 0,
            dm_class: None,
            edit_watermark: None,
            participating: false,
            participants: Vec::new(),
            anchors: Vec::new(),
            owners: owners
                .iter()
                .map(|(project, role)| SlackThreadOwner {
                    project: project.to_string(),
                    team_role: role.map(str::to_owned),
                })
                .collect(),
        }
    }

    /// **A thread's high-water and page cursor live and die with its row.**
    /// The removal deletes both in the row's own transaction, and a write
    /// that races the removal (a hand-off whose row was just pruned) cannot
    /// leave an orphan behind: a re-followed thread must not inherit the old
    /// destination's position.
    #[test]
    fn a_thread_high_water_lives_and_dies_with_its_row() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let owner = SlackThreadOwner { project: "forge".to_owned(), team_role: None };
        set_thread(&db, "acme", "C1", "100.0", &thread_record("100.0", &[("forge", None)]))
            .expect("seed the row");

        set_thread_delivery(&db, "acme", "C1", "100.0", &owner, "150.0", 0).expect("write");
        set_reply_resume(&db, "acme", "C1", "100.0", Some("5"), 0).expect("write the page cursor");
        assert_eq!(
            thread_delivery(&db, "acme", "C1", "100.0", &owner).expect("read"),
            Some("150.0".to_owned()),
        );
        assert_eq!(reply_resume(&db, "acme", "C1", "100.0").expect("read"), Some("5".to_owned()),);

        assert!(remove_thread(&db, "acme", "C1", "100.0").expect("remove"));
        assert_eq!(
            thread_delivery(&db, "acme", "C1", "100.0", &owner).expect("read"),
            None,
            "the high-water goes with the row",
        );
        assert_eq!(
            reply_resume(&db, "acme", "C1", "100.0").expect("read"),
            None,
            "and so does the reply page cursor",
        );

        // A hand-off racing the removal finds no row and writes nothing.
        set_thread_delivery(&db, "acme", "C1", "100.0", &owner, "160.0", 0).expect("a late write");
        assert_eq!(
            thread_delivery(&db, "acme", "C1", "100.0", &owner).expect("read"),
            None,
            "no row, no high-water",
        );
    }

    /// The mention seen set, the scope instant and the two page cursors
    /// round-trip through the store: each is keyed under its own prefix, so
    /// a scope, a conversation and a thread cannot read one another's mark.
    #[test]
    fn the_new_slack_marks_round_trip() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        mark_mentions_delivered(
            &db,
            "acme",
            &[("C1".to_owned(), "100.0".to_owned()), ("C2".to_owned(), "200.0".to_owned())],
        )
        .expect("mention write");
        let seen = mention_delivered(&db, "acme").expect("mention read");
        assert_eq!(seen.len(), 2, "both hits are remembered: {seen:?}");
        assert!(mention_delivered(&db, "beta").expect("other workspace").is_empty());

        set_sweep_instant(&db, "acme", "dms", "1700000000.000000").expect("instant write");
        assert_eq!(
            sweep_instant(&db, "acme", "dms").expect("instant read"),
            Some("1700000000.000000".to_owned()),
        );
        assert_eq!(sweep_instant(&db, "acme", "conversations").expect("other scope"), None);

        set_history_resume(&db, "acme", "C1", Some("3")).expect("history write");
        assert_eq!(history_resume(&db, "acme", "C1").expect("history read"), Some("3".to_owned()));
        set_history_resume(&db, "acme", "C1", None).expect("history clear");
        assert_eq!(history_resume(&db, "acme", "C1").expect("history read"), None);

        set_thread(&db, "acme", "C1", "100.0", &thread_record("100.0", &[("forge", None)]))
            .expect("seed the thread the page cursor belongs to");
        set_reply_resume(&db, "acme", "C1", "100.0", Some("5"), 0).expect("reply write");
        assert_eq!(
            reply_resume(&db, "acme", "C1", "100.0").expect("reply read"),
            Some("5".to_owned()),
        );
        assert_eq!(
            reply_resume(&db, "acme", "C1", "200.0").expect("another thread"),
            None,
            "a reply cursor is keyed by its parent",
        );
        set_reply_resume(&db, "acme", "C1", "300.0", Some("9"), 0).expect("a rowless write");
        assert_eq!(
            reply_resume(&db, "acme", "C1", "300.0").expect("the rowless thread"),
            None,
            "a thread with no row gets no page cursor",
        );
    }

    /// **An unchanged high-water is not a write.** The `Unchanged` answer is
    /// the no-commit assertion the unchanged-skip needs: a repeated hand-off
    /// and an out-of-order older one both answer it, while a moved value
    /// answers `Written`.
    #[test]
    fn an_unchanged_thread_high_water_is_not_a_write() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let owner = SlackThreadOwner { project: "forge".to_owned(), team_role: None };
        set_thread(&db, "acme", "C1", "100.0", &thread_record("100.0", &[("forge", None)]))
            .expect("seed the row");

        assert_eq!(
            set_thread_delivery(&db, "acme", "C1", "100.0", &owner, "150.0", 0)
                .expect("first write"),
            ThreadWrite::Written,
            "a higher high-water is written",
        );
        assert_eq!(
            set_thread_delivery(&db, "acme", "C1", "100.0", &owner, "150.0", 0)
                .expect("a repeated hand-off"),
            ThreadWrite::Unchanged,
            "the same ts writes nothing",
        );
        assert_eq!(
            set_thread_delivery(&db, "acme", "C1", "100.0", &owner, "140.0", 0)
                .expect("an out-of-order hand-off"),
            ThreadWrite::Unchanged,
            "an older ts does not move the high-water and writes nothing",
        );
        assert_eq!(
            set_thread_delivery(&db, "acme", "C1", "100.0", &owner, "160.0", 0)
                .expect("a later ts"),
            ThreadWrite::Written,
            "a newer ts writes",
        );
    }

    /// **A page cursor lands only on the row it was read from.** A walk that
    /// listed a thread before a prune must not write its page onto the row
    /// that replaced it: the new row's first whole read would resume
    /// mid-thread and skip the replies its seed was chosen to deliver.
    #[test]
    fn a_reply_page_cursor_from_a_replaced_row_is_refused() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        set_thread(&db, "acme", "C1", "100.0", &thread_record("100.0", &[("forge", None)]))
            .expect("seed the first row");
        // The walk listed generation 0. The row is pruned and a re-follow
        // creates it again under the same key with a new generation.
        assert!(remove_thread(&db, "acme", "C1", "100.0").expect("prune"));
        let mut fresh = thread_record("250.0", &[("forge", None)]);
        fresh.generation = 7;
        set_thread(&db, "acme", "C1", "100.0", &fresh).expect("re-follow");

        assert_eq!(
            set_reply_resume(&db, "acme", "C1", "100.0", Some("3"), 0)
                .expect("the stale walk's write"),
            ThreadWrite::Unchanged,
            "the stale generation's page cursor is refused",
        );
        assert_eq!(
            reply_resume(&db, "acme", "C1", "100.0").expect("the page cursor"),
            None,
            "and nothing was written",
        );

        assert_eq!(
            set_reply_resume(&db, "acme", "C1", "100.0", Some("3"), 7)
                .expect("the current row's write"),
            ThreadWrite::Written,
            "the row's own generation writes",
        );
        assert_eq!(
            reply_resume(&db, "acme", "C1", "100.0").expect("the page cursor"),
            Some("3".to_owned()),
        );
    }

    /// **A delivery high-water from a replaced row is refused.** The same
    /// generation guard the page cursor carries: a walk that listed the old
    /// row must not hand its position to the row that replaced it.
    #[test]
    fn a_thread_high_water_from_a_replaced_row_is_refused() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let owner = SlackThreadOwner { project: "forge".to_owned(), team_role: None };

        set_thread(&db, "acme", "C1", "100.0", &thread_record("100.0", &[("forge", None)]))
            .expect("seed the first row");
        assert!(remove_thread(&db, "acme", "C1", "100.0").expect("prune"));
        let mut fresh = thread_record("250.0", &[("forge", None)]);
        fresh.generation = 7;
        set_thread(&db, "acme", "C1", "100.0", &fresh).expect("re-follow");

        assert_eq!(
            set_thread_delivery(&db, "acme", "C1", "100.0", &owner, "150.0", 0)
                .expect("the stale walk's write"),
            ThreadWrite::Unchanged,
            "the stale generation's high-water is refused",
        );
        assert_eq!(
            thread_delivery(&db, "acme", "C1", "100.0", &owner).expect("the high-water"),
            None,
        );
        assert_eq!(
            set_thread_delivery(&db, "acme", "C1", "100.0", &owner, "160.0", 7)
                .expect("the current row's write"),
            ThreadWrite::Written,
            "the row's own generation writes",
        );
        assert_eq!(
            thread_delivery(&db, "acme", "C1", "100.0", &owner).expect("the high-water"),
            Some("160.0".to_owned()),
        );
    }

    /// **An undecodable mention set is healed, not re-read forever.** The
    /// mention pass reads this set every fifteen seconds and its write path
    /// skips empty passes, so a reset that is not persisted would make the
    /// warn repeat for the life of the process and leave the durable set
    /// unreadable.
    #[test]
    fn an_undecodable_mention_set_is_healed_on_the_first_read() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        {
            let txn = db.database().begin_write().expect("write txn");
            let mut table = txn.open_table(MENTION_DELIVERED).expect("the mention table");
            table.insert("acme", "not json").expect("seed an undecodable set");
            drop(table);
            txn.commit().expect("commit");
        }

        assert!(
            mention_delivered(&db, "acme").expect("the reset read").is_empty(),
            "the undecodable set reads as empty",
        );
        {
            // The heal itself: without the persisted reset this row still
            // holds the undecodable bytes, and the second half of the test
            // below cannot tell the difference.
            let txn = db.database().begin_read().expect("read txn");
            let table = txn.open_table(MENTION_DELIVERED).expect("the mention table");
            let raw = table.get("acme").expect("raw read").expect("the healed row");
            assert_eq!(raw.value(), "[]", "the reset set itself was persisted");
        }
        // The reset was persisted: a new hit appends to a valid set rather
        // than replacing an unreadable one, and the next read decodes.
        mark_mentions_delivered(&db, "acme", &[("C1".to_owned(), "100.0".to_owned())])
            .expect("write after the heal");
        assert_eq!(
            mention_delivered(&db, "acme").expect("the healed read"),
            vec![("C1".to_owned(), "100.0".to_owned())],
            "the healed set holds the new hit and decodes",
        );
    }

    /// **A thread resume mark is cleared only while it still names the
    /// conversation.** The compare and the clear are one transaction, so a
    /// mark a pass writes for another conversation between them cannot be
    /// erased.
    #[test]
    fn a_thread_resume_mark_is_cleared_only_while_it_names_the_conversation() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        set_thread_resume(&db, "acme", "dms", Some("C1\u{0}100.0")).expect("seed the mark");
        assert!(
            !clear_thread_resume_if_names(&db, "acme", "dms", "C2")
                .expect("a different conversation"),
            "a mark naming another conversation is left alone",
        );
        assert_eq!(
            thread_resume(&db, "acme", "dms").expect("the mark"),
            Some("C1\u{0}100.0".to_owned()),
            "and it still names the thread the walk needs",
        );
        assert!(
            clear_thread_resume_if_names(&db, "acme", "dms", "C1").expect("the named conversation"),
            "the mark naming the conversation is cleared",
        );
        assert_eq!(thread_resume(&db, "acme", "dms").expect("the mark"), None);
        assert!(
            !clear_thread_resume_if_names(&db, "acme", "dms", "C1").expect("an absent mark"),
            "a second clear has nothing to do",
        );
    }

    #[test]
    fn a_thread_record_round_trips_with_its_owners_and_verbatim_cursor() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        let record = SlackThreadRecord {
            participating: true,
            edit_watermark: Some("1700000000.000400".to_owned()),
            ..thread_record("1700000000.000100", &[("forge", Some("tester")), ("forge", None)])
        };
        set_thread(&db, "acme", "C1", "100.000001", &record).expect("set");
        let back = thread(&db, "acme", "C1", "100.000001").expect("get").expect("present");
        assert_eq!(back.cursor, "1700000000.000100", "the cursor survives verbatim");
        assert_eq!(
            back.edit_watermark.as_deref(),
            Some("1700000000.000400"),
            "the edit stamp survives, or a restart re-offers the correction",
        );
        assert_eq!(back.owners.len(), 2, "both owners ride along");
        assert_eq!(back.owners[0].team_role.as_deref(), Some("tester"));
        assert!(
            back.participating,
            "and the verdict survives: losing it would re-read whole threads",
        );
    }

    /// **A seed anchor round-trips through the real store.** The legacy
    /// anchor carries no subscription id, which is exactly the variant a
    /// serde change could lose; the store must hand it back unchanged -
    /// owner, origin and class - or a reconciled row loses its pre-anchor
    /// owners on the next restart.
    #[test]
    fn a_seed_anchor_round_trips_through_the_store() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let legacy = forge_primitives::slack::ThreadOwnerAnchor::legacy(SlackThreadOwner {
            project: "forge".to_owned(),
            team_role: Some("tester".to_owned()),
        });
        let mut record = thread_record("1700000000.000100", &[]);
        record.anchors.push(legacy.clone());
        record.owners.push(legacy.owner().clone());
        set_thread(&db, "acme", "C1", "100.000001", &record).expect("set");
        let back = thread(&db, "acme", "C1", "100.000001").expect("get").expect("present");
        assert_eq!(back.anchors, vec![legacy], "the subscription-less seed anchor survives");
        assert_eq!(back.owners.len(), 1, "and its owner rides as the delivery set");
    }

    #[test]
    fn a_thread_row_is_scoped_to_workspace_conversation_and_parent() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        let record = thread_record("100.1", &[("forge", None)]);
        set_thread(&db, "acme", "C1", "100.000001", &record).expect("set acme/C1/100");
        set_thread(&db, "acme", "C1", "200.000002", &record).expect("set acme/C1/200");
        set_thread(&db, "beta", "C1", "100.000001", &record).expect("set beta/C1/100");
        set_thread(&db, "acme", "C2", "100.000001", &record).expect("set acme/C2/100");

        assert_eq!(
            threads_for(&db, "acme", "C1").expect("list").len(),
            2,
            "only acme/C1 rows are that conversation's threads",
        );
        assert!(
            thread(&db, "acme", "C1", "100.000001").expect("get").is_some(),
            "the parent ts is part of the key, not an overwrite",
        );
        assert_eq!(thread(&db, "acme", "C1", "999.9").expect("get"), None);
    }

    /// The pre-owner call shape: a row written with no owner, which is what
    /// an old row is.
    fn record_ownerless(db: &Db, workspace: &str, conversation: &str, ts: &str, now: u64) {
        record_own_post(db, workspace, conversation, ts, now, None).expect("record");
    }

    fn own_ownerless(db: &Db, workspace: &str, conversation: &str, ts: &str) -> bool {
        own_post_by(db, workspace, conversation, ts, None).expect("read")
    }

    #[test]
    fn an_own_post_is_known_only_in_the_conversation_it_was_recorded() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        record_ownerless(&db, "acme", "C1", "100.000001", 1_700_000_000);

        assert!(own_ownerless(&db, "acme", "C1", "100.000001"), "the recorded ts is an own post");
        assert!(!own_ownerless(&db, "acme", "C1", "100.000002"), "a ts never recorded is not");
        assert!(!own_ownerless(&db, "acme", "C2", "100.000001"), "another conversation is not");
        assert!(!own_ownerless(&db, "beta", "C1", "100.000001"), "another workspace is not");
        assert!(
            !own_ownerless(&db, "acme", "C1", "100.0000010"),
            "the ts is compared verbatim, never as a number - both parse to the same f64",
        );
    }

    /// The ledger is bounded two ways: a conversation keeps only its newest
    /// rows, and a row past the age is dropped. Both apply when that
    /// conversation next records a post, so a quiet conversation keeps what
    /// it had. Without either the table grows for the process's whole life.
    #[test]
    fn the_ledger_keeps_only_recent_own_posts() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let now = 1_700_000_000;
        // Slack ts shape: the same-width seconds prefix, so key order and
        // time order agree the way they do on the wire.
        let ts = |offset: u64| format!("{}.000001", now + offset);

        for offset in 0..OWN_POST_KEEP as u64 {
            record_ownerless(&db, "acme", "C1", &ts(offset), now);
        }
        // Re-recording a row already held - an edit, a share read again -
        // refreshes it and prunes nothing.
        record_ownerless(&db, "acme", "C1", &ts(5), now);
        assert!(
            own_ownerless(&db, "acme", "C1", &ts(0)) && own_ownerless(&db, "acme", "C1", &ts(5)),
            "a re-recorded ts is not counted twice",
        );

        record_ownerless(&db, "acme", "C1", &ts(OWN_POST_KEEP as u64), now);
        assert!(
            !own_ownerless(&db, "acme", "C1", &ts(0)),
            "the oldest row past the count bound is dropped",
        );
        assert!(
            own_ownerless(&db, "acme", "C1", &ts(1)),
            "exactly one row is dropped: the next-oldest survives",
        );
        assert!(own_ownerless(&db, "acme", "C1", &ts(OWN_POST_KEEP as u64)), "the new row is kept");

        // The age bound is exclusive: a row recorded exactly at the cutoff
        // is still recent.
        let old = now.saturating_sub(OWN_POST_MAX_AGE_SECS);
        record_ownerless(&db, "acme", "C1", &ts(9_000), old);
        record_ownerless(&db, "acme", "C1", &ts(9_001), now);
        assert!(
            own_ownerless(&db, "acme", "C1", &ts(9_000)),
            "a row exactly at the age bound is kept",
        );
        record_ownerless(&db, "acme", "C1", &ts(9_002), now + 1);
        assert!(
            !own_ownerless(&db, "acme", "C1", &ts(9_000)),
            "a row past the age bound is dropped on the next write",
        );
    }

    /// `range(prefix..)` is a lower bound, not a filter: without the prefix
    /// guard a conversation's count bound would count every later-sorting
    /// conversation's rows and prune them, and those conversations would
    /// then echo their own posts. The filled conversation deliberately
    /// sorts AFTER the recording one, or the mutant passes anyway.
    #[test]
    fn recording_one_conversation_never_prunes_another() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let now = 1_700_000_000;
        let ts = |offset: u64| format!("{}.000001", now + offset);

        for offset in 0..OWN_POST_KEEP as u64 {
            record_ownerless(&db, "acme", "C2", &ts(offset), now);
        }
        record_ownerless(&db, "acme", "C1", &ts(9_000), now);

        assert!(
            own_ownerless(&db, "acme", "C2", &ts(0)),
            "another conversation's oldest row survives the write",
        );
        assert!(
            own_ownerless(&db, "acme", "C1", &ts(9_000)),
            "and the recording conversation keeps its row",
        );
    }

    fn owner(project: &str, role: Option<&str>) -> SlackThreadOwner {
        SlackThreadOwner { project: project.to_owned(), team_role: role.map(str::to_owned) }
    }

    /// The mention guard's read: a row written by any session, and an old
    /// ownerless row, both answer true; an unrecorded ts, another
    /// conversation and another workspace answer false. The port's own
    /// wiring is what the fake cannot prove.
    #[test]
    fn own_post_any_reads_a_row_written_by_anyone() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        record_own_post(
            &db,
            "acme",
            "C1",
            "100.000001",
            1_700_000_000,
            Some(&owner("forge", Some("a"))),
        )
        .expect("record");
        record_ownerless(&db, "acme", "C1", "100.000002", 1_700_000_000);

        assert!(
            own_post_any(&db, "acme", "C1", "100.000001").expect("read"),
            "a session's row answers",
        );
        assert!(
            own_post_any(&db, "acme", "C1", "100.000002").expect("read"),
            "an old ownerless row answers",
        );
        assert!(
            !own_post_any(&db, "acme", "C1", "100.000003").expect("read"),
            "an unrecorded ts does not",
        );
        assert!(
            !own_post_any(&db, "acme", "C2", "100.000001").expect("read"),
            "another conversation does not",
        );
        assert!(
            !own_post_any(&db, "beta", "C1", "100.000001").expect("read"),
            "another workspace does not",
        );
    }

    /// A row written before the ledger carried sessions: the value is the
    /// bare recording time, with no owner beside it. It keeps today's
    /// behaviour, suppressing for every session - the degrade path a live
    /// database's existing rows take.
    #[test]
    fn an_own_post_row_written_before_owners_suppresses_for_every_session() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let ts = "1700000000.000100";
        // The old writer, byte for byte: the table's original value type and
        // no owner entry.
        {
            let txn = db.database().begin_write().expect("write");
            {
                let mut table = txn.open_table(OWN_POSTS).expect("old table");
                table.insert(own_post_key("acme", "C1", ts).as_str(), 1_700_000_000).expect("row");
            }
            txn.commit().expect("commit");
        }

        assert!(
            own_post_by(&db, "acme", "C1", ts, Some(&owner("forge", None))).expect("read"),
            "an ownerless row refuses the orchestrator",
        );
        assert!(
            own_post_by(&db, "acme", "C1", ts, Some(&owner("forge", Some("tester"))))
                .expect("read"),
            "and refuses a thread in the same project",
        );
        assert!(
            own_post_by(&db, "acme", "C1", ts, None).expect("read"),
            "and refuses a caller whose owner could not be resolved",
        );
    }

    /// A post recorded by one session is suppressed only for that session:
    /// every other participant in the thread still receives it.
    #[test]
    fn an_own_post_recorded_by_a_session_suppresses_only_for_that_session() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let ts = "1700000000.000100";
        let poster = owner("forge", Some("tester"));
        record_own_post(&db, "acme", "C1", ts, 1_700_000_000, Some(&poster)).expect("record");

        assert!(
            own_post_by(&db, "acme", "C1", ts, Some(&poster)).expect("read"),
            "the session that posted it never receives its own words",
        );
        assert!(
            !own_post_by(&db, "acme", "C1", ts, Some(&owner("forge", None))).expect("read"),
            "the orchestrator in the same project does",
        );
        assert!(
            !own_post_by(&db, "acme", "C1", ts, Some(&owner("forge", Some("other"))))
                .expect("read"),
            "and so does another thread",
        );
        assert!(
            !own_post_by(&db, "acme", "C1", ts, None).expect("read"),
            "a caller whose owner did not resolve is not the poster",
        );
    }

    /// An expired row takes its owner entry with it. A later re-record of
    /// the same ts without an owner must read as the old ownerless shape,
    /// not inherit the pruned session's owner and stay hidden from everyone
    /// else.
    #[test]
    fn pruning_a_row_takes_its_owner_entry_too() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let now = 1_700_000_000;
        let ts = format!("{now}.000001");
        record_own_post(&db, "acme", "C1", &ts, now, Some(&owner("forge", Some("tester"))))
            .expect("record");

        let old = now.saturating_sub(OWN_POST_MAX_AGE_SECS);
        record_own_post(&db, "acme", "C1", &format!("{}.000002", now + 1), old, None)
            .expect("an old row");
        record_own_post(&db, "acme", "C1", &format!("{}.000003", now + 2), now + 1, None)
            .expect("a write one second on prunes the expired row");

        assert!(
            !own_post_by(&db, "acme", "C1", &ts, Some(&owner("forge", None))).expect("read"),
            "the expired row is gone",
        );
        record_own_post(&db, "acme", "C1", &ts, now + 2, None).expect("re-record ownerless");
        assert!(
            own_post_by(&db, "acme", "C1", &ts, Some(&owner("forge", Some("other"))))
                .expect("read"),
            "the re-recorded row is ownerless, so it suppresses for every session again",
        );
    }

    /// A thread row written before participants existed reads as holding
    /// none, and one written with them carries them back verbatim.
    #[test]
    fn a_thread_row_carries_its_participants_and_an_old_row_reads_empty() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        // The pre-change shape, serialised field for field.
        let legacy =
            r#"{"cursor":"100.1","edit_watermark":null,"owners":[],"participating":false}"#;
        {
            let txn = db.database().begin_write().expect("write");
            {
                let mut table = txn.open_table(THREADS).expect("threads");
                table.insert(thread_key("acme", "C1", "100.000001").as_str(), legacy).expect("row");
            }
            txn.commit().expect("commit");
        }
        let back = thread(&db, "acme", "C1", "100.000001").expect("read").expect("present");
        assert!(back.participants.is_empty(), "an old row holds no participants");
        assert_eq!(
            back.dm_class, None,
            "an old row's class is unknown, not channel: Some(false) here would walk legacy DM \
             rows as channels",
        );
        assert_eq!(back.generation, 0, "an old row predates generations");

        let record = SlackThreadRecord {
            participants: vec![owner("forge", Some("tester")), owner("forge", None)],
            ..thread_record("100.1", &[])
        };
        set_thread(&db, "acme", "C1", "200.000002", &record).expect("set");
        let back = thread(&db, "acme", "C1", "200.000002").expect("read").expect("present");
        assert_eq!(back.participants.len(), 2, "both participants ride along");
        assert_eq!(back.participants[0].team_role.as_deref(), Some("tester"));
    }

    #[test]
    fn removing_a_thread_row_removes_only_that_row() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        let record = thread_record("100.1", &[("forge", None)]);
        set_thread(&db, "acme", "C1", "100.000001", &record).expect("set");
        set_thread(&db, "acme", "C1", "200.000002", &record).expect("set");

        assert!(remove_thread(&db, "acme", "C1", "100.000001").expect("remove"));
        let left = threads_for(&db, "acme", "C1").expect("list");
        assert_eq!(left.len(), 1, "one row left");
        assert_eq!(left[0].0, "200.000002", "and it is not the removed one");
        assert!(!remove_thread(&db, "acme", "C1", "100.000001").expect("remove again"));
    }

    /// The two marks survive a restart: they are what keeps a throttled pass
    /// resuming where it stopped rather than at the head of the listing, and
    /// in-memory marks would lose that on the restart a throttle is most
    /// likely to precede. The kind is the function's, so a swap cannot read
    /// one mark under the other's key.
    #[test]
    fn the_two_marks_round_trip_and_are_scoped_to_their_workspace_scope_and_kind() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        assert_eq!(
            thread_resume(&db, "acme", "conversations").expect("a fresh database has no table"),
            None,
            "an absent table is no mark, not an error",
        );

        set_thread_resume(&db, "acme", "conversations", Some("C1\u{0}400.0")).expect("set");
        set_sweep_resume(&db, "acme", "dms", Some("D1")).expect("set");

        assert_eq!(
            thread_resume(&db, "acme", "conversations").expect("read").as_deref(),
            Some("C1\u{0}400.0"),
            "the mark survives verbatim: a rounded cursor would move the slice",
        );
        assert_eq!(
            sweep_resume(&db, "acme", "dms").expect("read").as_deref(),
            Some("D1"),
            "the two scopes keep their own marks",
        );
        assert_eq!(
            thread_resume(&db, "beta", "conversations").expect("read"),
            None,
            "another workspace is not this one's",
        );
        assert_eq!(
            sweep_resume(&db, "acme", "conversations").expect("read"),
            None,
            "and the two kinds do not share a slot",
        );
        assert_eq!(
            thread_resume(&db, "acme", "dms").expect("read"),
            None,
            "nor does one scope's kind answer for another scope's",
        );

        set_thread_resume(&db, "acme", "conversations", None).expect("clear");
        assert_eq!(
            thread_resume(&db, "acme", "conversations").expect("read"),
            None,
            "a clean pass clears the mark",
        );
    }

    /// Buffer tracing output so a discard's record can be read back.
    #[derive(Clone, Default)]
    struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("the capture is not poisoned").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn captured(emit: impl FnOnce()) -> String {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, emit);
        String::from_utf8_lossy(&capture.0.lock().expect("the capture is not poisoned"))
            .into_owned()
    }

    /// Write a row's bytes without going through serde: the shape a store
    /// whose schema drifted leaves behind.
    fn write_raw_thread(
        db: &Db,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        bytes: &str,
    ) {
        let txn = db.database().begin_write().expect("write txn");
        {
            let mut table = txn.open_table(THREADS).expect("the threads table");
            table
                .insert(thread_key(workspace, conversation, parent_ts).as_str(), bytes)
                .expect("insert the raw row");
        }
        txn.commit().expect("commit the raw row");
    }

    fn raw_thread(db: &Db, workspace: &str, conversation: &str, parent_ts: &str) -> Option<String> {
        let txn = db.database().begin_read().expect("read txn");
        let table = txn.open_table(THREADS).expect("the threads table");
        table
            .get(thread_key(workspace, conversation, parent_ts).as_str())
            .expect("raw read")
            .map(|value| value.value().to_owned())
    }

    /// The quarantined copy of a row, as the store kept it.
    fn quarantined(
        db: &Db,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Option<String> {
        let txn = db.database().begin_read().expect("read txn");
        let table = match txn.open_table(THREAD_QUARANTINE) {
            Ok(t) => t,
            // Nothing quarantined yet: the table is created by its first
            // write, so its absence is an empty quarantine.
            Err(redb::TableError::TableDoesNotExist(_)) => return None,
            Err(error) => panic!("the quarantine table: {error:?}"),
        };
        table
            .get(thread_key(workspace, conversation, parent_ts).as_str())
            .expect("quarantine read")
            .map(|value| value.value().to_owned())
    }

    fn write_raw_delivery(
        db: &Db,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
        ts: &str,
    ) {
        let key = delivery_key(&delivery_prefix(workspace, conversation, parent_ts), owner);
        let txn = db.database().begin_write().expect("write txn");
        {
            let mut table = txn.open_table(THREAD_DELIVERIES).expect("the deliveries table");
            table.insert(key.as_str(), ts).expect("insert the raw high-water");
        }
        txn.commit().expect("commit the raw high-water");
    }

    /// **Undecodable rows are quarantined and discarded by the listing, in
    /// one pass.** The failing shape is a pre-round-4 dev store's row; two
    /// of them go together. Both rows leave the live table and both sets of
    /// raw bytes land in the quarantine table (recoverable rather than
    /// destroyed), the high-water and reply mark that key off one go with
    /// its row, and ONE summary warn names the count - never one line per
    /// row on every pass.
    #[test]
    fn undecodable_thread_rows_are_quarantined_and_discarded_by_the_conversation_listing() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        set_thread(&db, "acme", "C1", "100.000001", &thread_record("100.0", &[])).expect("seed");
        write_raw_thread(&db, "acme", "C1", "200.000001", "{\"cursor\":");
        write_raw_thread(&db, "acme", "C1", "300.000001", "not a record either");
        let owner =
            SlackThreadOwner { project: "forge".to_owned(), team_role: Some("a".to_owned()) };
        write_raw_delivery(&db, "acme", "C1", "200.000001", &owner, "200.0");
        write_mark(&db, &reply_key("acme", "C1", "200.000001"), Some("3"))
            .expect("seed a reply mark");

        let log = captured(|| {
            let rows = threads_for(&db, "acme", "C1").expect("the listing answers");
            assert_eq!(rows.len(), 1, "only the decodable row is listed");
            assert_eq!(rows[0].0, "100.000001");
        });

        for parent in ["200.000001", "300.000001"] {
            assert!(
                raw_thread(&db, "acme", "C1", parent).is_none(),
                "the undecodable row {parent} is discarded, so the next follow re-anchors it",
            );
            assert!(
                quarantined(&db, "acme", "C1", parent).is_some(),
                "and its raw bytes are kept in quarantine",
            );
        }
        assert_eq!(
            quarantined(&db, "acme", "C1", "200.000001").as_deref(),
            Some("{\"cursor\":"),
            "the quarantined bytes are the row's own, exactly as stored",
        );
        assert!(
            thread_delivery(&db, "acme", "C1", "200.000001", &owner).expect("read").is_none(),
            "the discarded row's high-water goes with it",
        );
        assert!(
            reply_resume(&db, "acme", "C1", "200.000001").expect("read").is_none(),
            "and its reply page mark",
        );
        assert_eq!(
            log.matches("slack_thread_records_quarantined").count(),
            1,
            "one summary warn for the pass, not one per row: {log}",
        );
        assert!(log.contains("discarded=2"), "and it names the count: {log}");
    }

    /// The workspace-wide listing quarantines and discards the same shape
    /// across every conversation it reads.
    #[test]
    fn an_undecodable_thread_row_is_quarantined_by_the_workspace_listing() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        set_thread(&db, "acme", "C1", "100.000001", &thread_record("100.0", &[])).expect("seed");
        write_raw_thread(&db, "acme", "C2", "200.000001", "not a record");

        let log = captured(|| {
            let rows = threads_for_workspace(&db, "acme").expect("the listing answers");
            assert_eq!(rows.len(), 1, "only the decodable row is listed");
            assert_eq!((rows[0].0.as_str(), rows[0].1.as_str()), ("C1", "100.000001"));
        });

        assert!(
            raw_thread(&db, "acme", "C2", "200.000001").is_none(),
            "the undecodable row is discarded here too",
        );
        assert_eq!(
            quarantined(&db, "acme", "C2", "200.000001").as_deref(),
            Some("not a record"),
            "and its raw bytes are quarantined",
        );
        assert_eq!(
            log.matches("slack_thread_records_quarantined").count(),
            1,
            "one summary warn for the pass: {log}",
        );
        assert!(log.contains("discarded=1"), "and it names the count: {log}");
    }

    /// **An undecodable row reads as absent, is quarantined and discarded**,
    /// so the guarded update over it (a follow's create, a prune's judge)
    /// sees no row and writes fresh instead of failing or no-opping for
    /// ever - and the bytes are recoverable.
    #[test]
    fn an_undecodable_thread_row_reads_as_absent_and_is_quarantined() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        write_raw_thread(&db, "acme", "C1", "100.000001", "not a record");

        assert!(
            thread(&db, "acme", "C1", "100.000001").expect("the read answers").is_none(),
            "the undecodable row reads as absent",
        );
        assert!(
            raw_thread(&db, "acme", "C1", "100.000001").is_none(),
            "and the row itself is gone",
        );
        assert_eq!(
            quarantined(&db, "acme", "C1", "100.000001").as_deref(),
            Some("not a record"),
            "with its raw bytes kept in quarantine",
        );
    }

    /// The delivery high-water write quarantines and discards an undecodable
    /// row instead of reading it as "no row" and returning quietly for ever.
    #[test]
    fn the_high_water_write_quarantines_an_undecodable_row() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        write_raw_thread(&db, "acme", "C1", "100.000001", "not a record");
        let owner = SlackThreadOwner { project: "forge".to_owned(), team_role: None };
        write_raw_delivery(&db, "acme", "C1", "100.000001", &owner, "150.0");

        let wrote = set_thread_delivery(&db, "acme", "C1", "100.000001", &owner, "200.0", 0)
            .expect("the write answers");

        assert_eq!(wrote, ThreadWrite::Discarded, "the answer names the discard");
        assert!(
            raw_thread(&db, "acme", "C1", "100.000001").is_none(),
            "the undecodable row is discarded",
        );
        assert_eq!(
            quarantined(&db, "acme", "C1", "100.000001").as_deref(),
            Some("not a record"),
            "and its raw bytes are quarantined",
        );
        assert!(
            thread_delivery(&db, "acme", "C1", "100.000001", &owner).expect("read").is_none(),
            "and its high-water with it",
        );
    }

    /// The reply page-cursor write quarantines and discards an undecodable
    /// row instead of returning quietly and leaving it to be met by every
    /// walk.
    #[test]
    fn the_reply_resume_write_quarantines_an_undecodable_row() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        write_raw_thread(&db, "acme", "C1", "100.000001", "not a record");

        let wrote = set_reply_resume(&db, "acme", "C1", "100.000001", Some("3"), 0)
            .expect("the write answers");

        assert_eq!(wrote, ThreadWrite::Discarded, "the answer names the discard");
        assert!(
            raw_thread(&db, "acme", "C1", "100.000001").is_none(),
            "the undecodable row is discarded",
        );
        assert_eq!(
            quarantined(&db, "acme", "C1", "100.000001").as_deref(),
            Some("not a record"),
            "and its raw bytes are quarantined",
        );
        assert!(
            reply_resume(&db, "acme", "C1", "100.000001").expect("read").is_none(),
            "and no page mark is written for it",
        );
    }

    /// **The discard is a compare-and-delete.** The listing read the row as
    /// undecodable, but a follow may re-create it before the discard lands;
    /// the discard re-reads inside its transaction and leaves a row that now
    /// decodes alone - nothing deleted, nothing quarantined.
    #[test]
    fn a_discard_leaves_a_row_a_follow_re_created_alone() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        write_raw_thread(&db, "acme", "C1", "100.000001", "not a record");
        // Between the read and the discard, a follow re-creates the row.
        pause_thread_discard_for_test(|db| {
            set_thread(db, "acme", "C1", "100.000001", &thread_record("250.0", &[("forge", None)]))
                .expect("the follow's row");
        });

        let rows = threads_for(&db, "acme", "C1").expect("the listing answers");

        assert!(rows.is_empty(), "the stale read listed no row");
        let row = thread(&db, "acme", "C1", "100.000001")
            .expect("read")
            .expect("the follow's row survives the stale discard");
        assert_eq!(row.cursor, "250.0", "it is the follow's row, untouched");
        assert!(
            quarantined(&db, "acme", "C1", "100.000001").is_none(),
            "and a healthy row is not quarantined",
        );
    }

    /// **The single-row read's discard is a compare-and-delete too.** The
    /// read found the row undecodable, but a follow may re-create it before
    /// the discard lands; the discard re-reads inside its transaction and
    /// leaves a row that now decodes alone - the read answers the fresh
    /// row, and nothing is deleted or quarantined.
    #[test]
    fn a_single_read_discard_leaves_a_row_a_follow_re_created_alone() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        write_raw_thread(&db, "acme", "C1", "100.000001", "not a record");
        // Between the read and the discard, a follow re-creates the row.
        pause_thread_single_discard_for_test(|db| {
            set_thread(db, "acme", "C1", "100.000001", &thread_record("250.0", &[("forge", None)]))
                .expect("the follow's row");
        });

        let read = thread(&db, "acme", "C1", "100.000001").expect("the read answers");

        let record = read.expect("the fresh row survives the stale discard and is answered");
        assert_eq!(record.cursor, "250.0", "it is the follow's row, untouched");
        assert!(
            quarantined(&db, "acme", "C1", "100.000001").is_none(),
            "and a healthy row is not quarantined",
        );
    }

    /// **A single read whose row vanished before the discard answers
    /// absent.** The pause deletes the raw row in the window; the
    /// compare-and-delete re-reads, finds nothing, and answers `Ok(None)` -
    /// with nothing quarantined (there are no bytes left to keep, and none
    /// to mistake for a corrupt row) and no quarantine warn.
    #[test]
    fn a_single_read_discard_of_a_vanished_row_answers_absent() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        write_raw_thread(&db, "acme", "C1", "100.000001", "not a record");
        // Between the read and the discard, another hand deletes the row.
        pause_thread_single_discard_for_test(|db| {
            assert!(
                remove_thread(db, "acme", "C1", "100.000001").expect("the delete"),
                "the raw row is there to delete",
            );
        });

        let log = captured(|| {
            let read = thread(&db, "acme", "C1", "100.000001").expect("the read answers");
            assert!(read.is_none(), "a vanished row reads as absent");
        });

        assert!(
            quarantined(&db, "acme", "C1", "100.000001").is_none(),
            "nothing is quarantined for a row that was gone",
        );
        assert_eq!(
            log.matches("slack_thread_records_quarantined").count(),
            0,
            "and no quarantine warn fires: {log}",
        );
    }
}
