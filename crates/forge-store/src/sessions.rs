//! Session identity on the redb `sessions` table.
//!
//! One row per `(org, project, label)`, holding the `claude` session id
//! forge spawns or resumes that session under. The label carries the
//! role: [`ORCHESTRATOR_LABEL`] for a project's orchestrator, the thread's own label
//! otherwise, so no separate kind column is needed. The value is stored
//! as serde-json and the thread-only fields are absent on an orchestrator's row.

use anyhow::Context;
use redb::{ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

use super::Db;

const SESSIONS: TableDefinition<(&str, &str, &str), &[u8]> = TableDefinition::new("sessions");

/// The label a project's orchestrator is stored under. A thread stores its own
/// label, so the label alone says which role holds the row.
pub const ORCHESTRATOR_LABEL: &str = "orchestrator";

/// What a seat was doing when forge last had a say: whether it is open at
/// all, and whether it was working. The boot wave reads it to reopen the
/// seats that were open and kick only the ones that were working.
///
/// `Working` is the row's snapshot of the domain's own `working()`
/// predicate - a chat turn in flight, a prompt queued for the CLI, or
/// background work the CLI reported (subagents, background bash) - and
/// `forge-workspace` writes it from that predicate on every live event; a
/// death leaves the last state standing for the heal to read.
///
/// A thread is never `closed` by this model; its row reading `closed` or
/// absent is treated as `idle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatState {
    /// The seat is not open: the close door took it, and a bare boot
    /// leaves it shut. Naming the project opens it again.
    Closed,
    /// Open and working when forge last had a say. A boot or heal
    /// resumes this seat and hands it the restart note or its stored
    /// `resume_kick`.
    Working,
    /// Open with nothing working. A boot resumes it and hands it nothing.
    Idle,
}

impl SeatState {
    /// Whether a bare boot reopens this seat.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Idle | Self::Working)
    }
}

impl SessionRecord {
    /// Whether the seat was working when forge last wrote its row:
    /// [`SeatState::Working`]. A closed seat is never working; a row
    /// written before the field existed reads as parked.
    pub fn was_working(&self) -> bool {
        self.seat_state == Some(SeatState::Working)
    }
}

/// One session's identity, plus the thread fields a re-spawn needs.
/// `session_id` is absent on a row that has not recorded its occupant
/// yet; the thread-specific fields are absent on an orchestrator's row,
/// while `seat_state` belongs to every seat.
///
/// The identity is the row's key: the three fields are here because a
/// caller building a record has to name the row it writes, but they are
/// not stored in the body - every reader fills them from the key, and a
/// body that carried them anyway (written before this change) is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    #[serde(default, skip_serializing)]
    pub org: String,
    #[serde(default, skip_serializing)]
    pub project: String,
    #[serde(default, skip_serializing)]
    pub label: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub charter: Option<String>,
    #[serde(default)]
    pub kick: Option<String>,
    #[serde(default)]
    pub resume_kick: Option<String>,
    #[serde(default)]
    pub interactive: Option<bool>,
    /// Whether the seat is open and whether it was working. `Working` is
    /// the row's snapshot of the domain's `working()` predicate: a chat
    /// turn in flight, a prompt queued for the CLI, or background work
    /// the CLI reported. `None` is a row written before the field
    /// existed; the boot migration seeds those `Idle` once, so from then
    /// on the state is explicit.
    #[serde(default)]
    pub seat_state: Option<SeatState>,
    /// Whether the thread runs in a worktree, which fixes the directory
    /// its session starts in: `thread_tag_dir` reads it to compose the
    /// path. Absent on a row written before the field existed, and the
    /// spawn probes for it then - the row is what lets the launchpad and
    /// the boot wave ask the same question without a git probe of their
    /// own.
    #[serde(default)]
    pub is_git_repo: Option<bool>,
    /// The MCP families the spawn's allowlist restricted this thread to,
    /// canonicalised by the tool that wrote it (wire order, no
    /// duplicates - both `agents__spawn` and `agents__update` validate).
    /// `None` means every family, so a row written before the field
    /// existed keeps its full surface.
    #[serde(default)]
    pub mcp_families: Option<Vec<String>>,
    /// The tree the thread runs in, when the spawn pointed it somewhere
    /// other than the project's own directory: the resolved repo root,
    /// which is the only handle on where its JSONL lives once the session
    /// is not live. `None` is the project root, so a row written before
    /// the field existed reads as today.
    #[serde(default)]
    pub cwd: Option<String>,
    /// The engine this thread's own `agents__spawn` argument chose:
    /// `cli` (the `claude` CLI) or `forge` (the certified
    /// `claude-headless` port). Absent on a thread whose spawn stated no
    /// engine, so its launches keep resolving the project's key exactly
    /// as they always have. `cli` is a stated choice, not absence: a
    /// thread told to run the CLI stays on it after the project moves.
    #[serde(default)]
    pub engine: Option<forge_agent::client::Engine>,
}

/// A configured project as the migration needs it: its catalog key, and
/// the org and name its session rows are keyed by. `dynamic_workers` is
/// keyed by the catalog key alone, so the caller supplies the mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectIdentity {
    pub key: String,
    pub org: String,
    pub name: String,
}

/// The record for `(org, project, label)`, if the store holds one.
pub fn get(
    db: &Db,
    org: &str,
    project: &str,
    label: &str,
) -> anyhow::Result<Option<SessionRecord>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(SESSIONS) {
        Ok(t) => t,
        // A fresh database has no table until the first write; an absent
        // table is an empty store, not an error.
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let Some(value) = table.get((org, project, label))? else {
        return Ok(None);
    };
    decode(org, project, label, value.value()).map(Some)
}

/// Write `record`, replacing any prior row for the same identity.
pub fn put(db: &Db, record: &SessionRecord) -> anyhow::Result<()> {
    let value = serde_json::to_vec(record).context("serialize session record")?;
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(SESSIONS)?;
        table.insert(
            (record.org.as_str(), record.project.as_str(), record.label.as_str()),
            value.as_slice(),
        )?;
    }
    txn.commit()?;
    Ok(())
}

/// The bytes a row holds, so a test can assert what the body carries.
/// Test-only: every production read goes through [`get`] / [`list_all`].
#[cfg(any(test, feature = "testing"))]
pub fn raw_for_test(db: &Db, org: &str, project: &str, label: &str) -> anyhow::Result<Vec<u8>> {
    let txn = db.database().begin_read()?;
    let table = txn.open_table(SESSIONS)?;
    let value = table
        .get((org, project, label))?
        .ok_or_else(|| anyhow::anyhow!("no sessions row for {org}/{project}/{label}"))?;
    Ok(value.value().to_vec())
}

/// Write raw bytes at a row, so a test can plant a record that will not
/// decode. Test-only: every production write goes through [`put`].
#[cfg(any(test, feature = "testing"))]
pub fn put_raw_for_test(
    db: &Db,
    org: &str,
    project: &str,
    label: &str,
    value: &[u8],
) -> anyhow::Result<()> {
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(SESSIONS)?;
        table.insert((org, project, label), value)?;
    }
    txn.commit()?;
    Ok(())
}

/// Rewrite the engine spelling a row written before the built-in flip
/// carries: `"default"` meant the `claude` CLI, and the engine type's serde
/// now accepts only `"cli"` and `"forge"`.
///
/// **A durable-store rewrite, not a decode shim.** Without it an old body
/// fails to decode: `list_all` skips the row with a warning, so the boot
/// wave never re-spawns that thread, and `get` errors on its seat. The
/// enum's own serde stays strict, so `forge.toml` and the wire still refuse
/// the old word and the boot migration is the one place it is understood.
/// Every other row keeps its exact bytes.
///
/// Non-fatal at the call site, like the durable loads: a failure leaves the
/// old rows unread for this boot and the next one tries again.
pub fn migrate_engine_spelling(db: &Db) -> anyhow::Result<usize> {
    let stale = {
        let txn = db.database().begin_read()?;
        let table = match txn.open_table(SESSIONS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let mut stale: Vec<((String, String, String), Vec<u8>)> = Vec::new();
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(mut body) = serde_json::from_slice::<serde_json::Value>(value.value()) else {
                continue;
            };
            let Some(engine) = body.get_mut("engine") else { continue };
            if engine.as_str() != Some("default") {
                continue;
            }
            let (org, project, label) = key.value();
            let (org, project, label) = (org.to_owned(), project.to_owned(), label.to_owned());
            *engine = serde_json::Value::String("cli".to_owned());
            let bytes = serde_json::to_vec(&body).with_context(|| {
                format!("encode the migrated session row {org}/{project}/{label}")
            })?;
            stale.push(((org, project, label), bytes));
        }
        stale
    };
    if stale.is_empty() {
        return Ok(0);
    }
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(SESSIONS)?;
        for ((org, project, label), bytes) in &stale {
            table
                .insert((org.as_str(), project.as_str(), label.as_str()), bytes.as_slice())
                .with_context(|| format!("rewrite the session row {org}/{project}/{label}"))?;
        }
    }
    txn.commit()?;
    Ok(stale.len())
}

/// Rewrite the seat-state spelling a row written before the working
/// rename carries: `"in_turn"` was the state of a turn in flight and is
/// now the wider `"working"` state.
///
/// **A durable-store rewrite, not a decode shim.** Without it an old
/// body fails to decode: `list_all` skips the row with a warning, so the
/// boot wave never re-spawns that thread, and `get` errors on its seat.
/// The enum's own serde stays strict, so the migration is the one place
/// the old word is understood. Every other row keeps its exact bytes.
///
/// Non-fatal at the call site, like the engine spelling pass: a failure
/// leaves the old rows unread for this boot and the next one tries again.
pub fn migrate_seat_state_spelling(db: &Db) -> anyhow::Result<usize> {
    let stale = {
        let txn = db.database().begin_read()?;
        let table = match txn.open_table(SESSIONS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let mut stale: Vec<((String, String, String), Vec<u8>)> = Vec::new();
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(mut body) = serde_json::from_slice::<serde_json::Value>(value.value()) else {
                continue;
            };
            let Some(seat_state) = body.get_mut("seat_state") else { continue };
            if seat_state.as_str() != Some("in_turn") {
                continue;
            }
            let (org, project, label) = key.value();
            let (org, project, label) = (org.to_owned(), project.to_owned(), label.to_owned());
            *seat_state = serde_json::Value::String("working".to_owned());
            let bytes = serde_json::to_vec(&body).with_context(|| {
                format!("encode the migrated session row {org}/{project}/{label}")
            })?;
            stale.push(((org, project, label), bytes));
        }
        stale
    };
    if stale.is_empty() {
        return Ok(0);
    }
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(SESSIONS)?;
        for ((org, project, label), bytes) in &stale {
            table
                .insert((org.as_str(), project.as_str(), label.as_str()), bytes.as_slice())
                .with_context(|| format!("rewrite the session row {org}/{project}/{label}"))?;
        }
    }
    txn.commit()?;
    Ok(stale.len())
}

/// Every row for `(org, project)`, in label order. What a project's orchestrator
/// reads to re-spawn its persisted threads.
pub fn list_for_project(db: &Db, org: &str, project: &str) -> anyhow::Result<Vec<SessionRecord>> {
    Ok(list_all(db)?.into_iter().filter(|row| row.org == org && row.project == project).collect())
}

/// One persisted row, without its body: what a caller needs to decide
/// whether that row's thread can still start.
pub struct ThreadRowIndex {
    pub org: String,
    pub project: String,
    pub label: String,
    pub session_id: Option<String>,
    pub is_git_repo: Option<bool>,
    /// The tree the row records, `None` for the project's own directory.
    /// Read here because the launchpad, the boot wave and the cron wake
    /// all compose the directory a row would start in, and the rule for
    /// that composition is one.
    pub cwd: Option<String>,
}

/// What [`ThreadRowIndex`] reads out of a row's body. Deserialising into
/// this rather than [`SessionRecord`] is the point: serde skips what it is
/// not asked for, so the charter - kilobytes on a project's orchestrator row - is
/// never allocated. The identity is not here because it is not in the
/// body: the key carries it, and this reader takes it from there.
///
/// A body that is not a record at all fails here exactly as it fails
/// [`SessionRecord`], so the two readers agree on every row a running
/// forge writes. They part company only for a body whose identity fields
/// are the wrong type, which this reader no longer parses: a corrupted
/// store rather than a shape forge produces.
#[derive(Deserialize)]
struct RowStart {
    session_id: Option<String>,
    is_git_repo: Option<bool>,
    #[serde(default)]
    cwd: Option<String>,
}

/// Every row's identity plus the fields that say whether its thread can
/// still start, in key order.
///
/// A caller needs this rather than `(org, project, label)` alone because
/// the launchpad decides a row is still real from its recorded gitness
/// and its stored id, and it needs [`list_all`] rather than this only if
/// it also wants the charter.
pub fn thread_row_index(db: &Db) -> anyhow::Result<Vec<ThreadRowIndex>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(SESSIONS) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in table.iter()? {
        let (key, value) = entry?;
        // A body that will not decode is not a row to offer. `list_all`
        // skips the same rows, and the boot wave reads through it, so
        // reporting one here would draw a thread the wave never starts.
        // The loss is reported by `list_all`'s warn, on the wave's read.
        let Ok(start) = serde_json::from_slice::<RowStart>(value.value()) else {
            continue;
        };
        let (org, project, label) = key.value();
        // A label the reserved-label migration minted keeps a pre-cut
        // thread's history; it is not a thread the launchpad may offer or
        // the boot wave may start.
        if label.starts_with(super::reserved_label::LEGACY_PREFIX) {
            continue;
        }
        out.push(ThreadRowIndex {
            org: org.to_owned(),
            project: project.to_owned(),
            label: label.to_owned(),
            // An empty string is absence, not an id - see `decode`.
            session_id: start.session_id.filter(|id| !id.is_empty()),
            is_git_repo: start.is_git_repo,
            cwd: start.cwd,
        });
    }
    Ok(out)
}

/// Every session row, in key order.
pub fn list_all(db: &Db) -> anyhow::Result<Vec<SessionRecord>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(SESSIONS) {
        Ok(t) => t,
        // A fresh database has no table until the first write; an absent
        // table is an empty store, not an error.
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in table.iter()? {
        let (key, value) = entry?;
        let (row_org, row_project, row_label) = key.value();
        match decode(row_org, row_project, row_label, value.value()) {
            Ok(row) => out.push(row),
            // One undecodable row (schema drift, a corrupt blob) must not
            // hide the rest. The key stays readable when the value does
            // not, so name which session lost its row.
            Err(error) => {
                tracing::warn!(
                    target: "forge_store::sessions",
                    org = %row_org,
                    project = %row_project,
                    label = %row_label,
                    %error,
                    "skipping session row that failed to decode",
                );
            }
        }
    }
    Ok(out)
}

/// Merge `fields` onto the row at `(org, project, label)`, leaving an
/// absent field at its stored value. Returns whether a row existed; this
/// never creates one, because the row is what makes a thread re-spawn on
/// the next orchestrator connect.
pub fn update(db: &Db, fields: &SessionRecord) -> anyhow::Result<bool> {
    let Some(mut row) = get(db, &fields.org, &fields.project, &fields.label)? else {
        return Ok(false);
    };
    // `Option::clone_from` overwrites, so each guard is what keeps an
    // absent field at its stored value.
    if fields.session_id.is_some() {
        row.session_id.clone_from(&fields.session_id);
    }
    if fields.charter.is_some() {
        row.charter.clone_from(&fields.charter);
    }
    if fields.kick.is_some() {
        row.kick.clone_from(&fields.kick);
    }
    if fields.resume_kick.is_some() {
        row.resume_kick.clone_from(&fields.resume_kick);
    }
    if fields.interactive.is_some() {
        row.interactive = fields.interactive;
    }
    if fields.seat_state.is_some() {
        row.seat_state = fields.seat_state;
    }
    if fields.is_git_repo.is_some() {
        row.is_git_repo = fields.is_git_repo;
    }
    // An empty list is the reset: it means every family, which the row
    // stores as absence.
    if let Some(families) = &fields.mcp_families {
        row.mcp_families = if families.is_empty() { None } else { Some(families.clone()) };
    }
    // `cwd` has no arm on purpose: a thread's tree is fixed at spawn, so
    // nothing that merges onto a row moves it.
    put(db, &row)?;
    Ok(true)
}

/// The one field `set_seat_state` compares before it pays for a full row
/// decode; every other field is skipped without being materialised.
#[derive(Deserialize)]
struct RowSeatState {
    #[serde(default)]
    seat_state: Option<SeatState>,
}

fn get_raw(db: &Db, org: &str, project: &str, label: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(SESSIONS) {
        Ok(table) => table,
        // A fresh database has no table until the first write; an absent
        // table is an empty store, not an error.
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(table.get((org, project, label))?.map(|value| value.value().to_vec()))
}

/// Move the row at `(org, project, label)` to `state`, keeping every other
/// field.
///
/// **`Closed` is authoritative.** Unless `reopen` states that an opening
/// door asked for the seat, a write leaves a closed row closed: the task a
/// close tore down can still drain a queued `/resume` or translate a
/// `Result`, and one of those writes landing would reopen a project the
/// user shut. Returns whether a row existed; a row that is not there is
/// not created, because the state describes an occupant the row names.
///
/// **The caller holds the workspace `db` mutex across the compare and the
/// write.** The compare reads the row once and the write reads it again, so
/// a future caller without that lock could replace a row that changed
/// between the two reads.
pub fn set_seat_state(
    db: &Db,
    org: &str,
    project: &str,
    label: &str,
    state: SeatState,
    reopen: bool,
) -> anyhow::Result<bool> {
    let Some(raw) = get_raw(db, org, project, label)? else { return Ok(false) };
    let current: RowSeatState =
        serde_json::from_slice(&raw).context("decode the session row's seat state")?;
    if current.seat_state == Some(state) {
        return Ok(true);
    }
    if !reopen && current.seat_state == Some(SeatState::Closed) {
        return Ok(true);
    }
    let Some(mut record) = get(db, org, project, label)? else { return Ok(false) };
    record.seat_state = Some(state);
    put(db, &record)?;
    Ok(true)
}

/// Put a row's seat state back to what it held before a refused spawn,
/// but only while the row still holds `expected` - the state that spawn
/// wrote. A newer decision (a close landing mid-spawn) stands: the
/// restore undoes the spawn's own write, never the reader's.
pub fn restore_seat_state(
    db: &Db,
    org: &str,
    project: &str,
    label: &str,
    state: Option<SeatState>,
    expected: SeatState,
) -> anyhow::Result<bool> {
    let Some(mut record) = get(db, org, project, label)? else { return Ok(false) };
    if record.seat_state != Some(expected) || record.seat_state == state {
        return Ok(false);
    }
    record.seat_state = state;
    put(db, &record)?;
    Ok(true)
}

/// The state the row at `(org, project, label)` holds, or `None` when the
/// row is absent or was written before the field existed.
pub fn seat_state(
    db: &Db,
    org: &str,
    project: &str,
    label: &str,
) -> anyhow::Result<Option<SeatState>> {
    Ok(get(db, org, project, label)?.and_then(|row| row.seat_state))
}

/// Seed every row written before `seat_state` existed with `Idle`, so the
/// first boot on this build reads an explicit state instead of absence.
/// Returns how many rows it seeded; a second run writes nothing.
pub fn seed_seat_state(db: &Db) -> anyhow::Result<usize> {
    let mut seeded = 0;
    for mut row in list_all(db)? {
        if row.seat_state.is_some() {
            continue;
        }
        row.seat_state = Some(SeatState::Idle);
        put(db, &row)?;
        seeded += 1;
    }
    Ok(seeded)
}

/// Drop the id a row pinned, keeping everything else it carries.
pub fn clear_session_id(db: &Db, org: &str, project: &str, label: &str) -> anyhow::Result<bool> {
    let Some(mut record) = get(db, org, project, label)? else { return Ok(false) };
    record.session_id = None;
    put(db, &record)?;
    Ok(true)
}

/// Delete the row at `(org, project, label)`. Returns whether one
/// existed. This is what stops a despawned thread coming back: the row is
/// the only thing a boot re-spawns from.
pub fn delete(db: &Db, org: &str, project: &str, label: &str) -> anyhow::Result<bool> {
    let txn = db.database().begin_write()?;
    let existed = {
        let mut table = txn.open_table(SESSIONS)?;
        table.remove((org, project, label))?.is_some()
    };
    txn.commit()?;
    Ok(existed)
}

fn decode(org: &str, project: &str, label: &str, value: &[u8]) -> anyhow::Result<SessionRecord> {
    let mut record: SessionRecord =
        serde_json::from_slice(value).context("decode session record")?;
    // The key is the single source of the identity, so a body written
    // before the identity left it cannot place its row anywhere else.
    org.clone_into(&mut record.org);
    project.clone_into(&mut record.project);
    label.clone_into(&mut record.label);
    // An empty string is absence, not an id: the bridge's id slot starts
    // empty, so a blank must never read back as a session to resume.
    if record.session_id.as_deref() == Some("") {
        record.session_id = None;
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn record(org: &str, project: &str, label: &str, session_id: Option<&str>) -> SessionRecord {
        SessionRecord {
            org: org.to_owned(),
            project: project.to_owned(),
            label: label.to_owned(),
            session_id: session_id.map(str::to_owned),
            charter: None,
            kick: None,
            resume_kick: None,
            interactive: None,
            seat_state: None,
            is_git_repo: None,
            mcp_families: None,
            cwd: None,
            engine: None,
        }
    }

    /// A record carrying only the fields an `update` supplies; the rest
    /// stay absent, which is what makes them keep their stored value.
    fn record_fields(
        org: &str,
        project: &str,
        label: &str,
        session_id: Option<&str>,
        kick: Option<&str>,
    ) -> SessionRecord {
        SessionRecord { kick: kick.map(str::to_owned), ..record(org, project, label, session_id) }
    }

    /// The family selection survives the store: written as spawned, read
    /// back whole; a row written before the field existed decodes as
    /// absent, which resolves to every family.
    #[test]
    fn the_family_selection_round_trips_and_old_rows_stay_absent() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        let mut row = record("Personal", "forge", "steward", None);
        row.mcp_families = Some(vec!["slack".to_owned(), "tasks".to_owned()]);
        put(&db, &row).expect("write");

        let read = get(&db, "Personal", "forge", "steward").expect("read").expect("row");
        assert_eq!(
            read.mcp_families,
            Some(vec!["slack".to_owned(), "tasks".to_owned()]),
            "the stored selection reads back whole"
        );

        let legacy = br#"{"session_id":null}"#;
        let decoded =
            decode("Personal", "forge", "old", legacy).expect("a legacy body still decodes");
        assert_eq!(
            decoded.mcp_families, None,
            "an absent field stays absent, never an invented set"
        );
    }

    /// A thread's own engine survives the store with its wire spelling, and
    /// a row written before the field existed decodes as absent - which is
    /// the config's key, exactly the behaviour every older thread has.
    /// `cli` is a stated choice here, not an absence: a thread spawned
    /// with `engine = "cli"` must stay on the `claude` CLI after its
    /// project's key moves to `forge`.
    #[test]
    fn the_threads_engine_round_trips_and_old_rows_stay_absent() {
        use forge_agent::client::Engine;

        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        let mut row = record("Personal", "forge", "port-hand", None);
        row.engine = Some(Engine::Forge);
        put(&db, &row).expect("write");
        let mut plain = record("Personal", "forge", "cli-hand", None);
        plain.engine = Some(Engine::Cli);
        put(&db, &plain).expect("write");

        let read = get(&db, "Personal", "forge", "port-hand").expect("read").expect("row");
        assert_eq!(read.engine, Some(Engine::Forge), "the thread's engine reads back whole");
        let body: serde_json::Value = serde_json::from_slice(
            &raw_for_test(&db, "Personal", "forge", "port-hand").expect("raw"),
        )
        .expect("the body is json");
        assert_eq!(
            body.get("engine").and_then(serde_json::Value::as_str),
            Some("forge"),
            "the stored spelling is the wire's own",
        );
        assert_eq!(
            get(&db, "Personal", "forge", "cli-hand").expect("read").and_then(|row| row.engine),
            Some(Engine::Cli),
            "an explicitly stated CLI is stored, not dropped as absence",
        );

        let legacy = br#"{"session_id":null}"#;
        let decoded =
            decode("Personal", "forge", "old", legacy).expect("a legacy body still decodes");
        assert_eq!(decoded.engine, None, "an absent engine stays absent, never an invented one");
    }

    /// **A row written before the built-in flip still reads.** v1.2.26's
    /// stored spelling for an explicitly stated CLI was `"default"`; the
    /// enum's serde now accepts only `"cli"` and `"forge"`, so that body
    /// fails to decode - `list_all` skips the thread and `get` errors on
    /// its seat. The boot migration rewrites the word in place, keeps the
    /// rest of the body, and leaves every other row's bytes alone.
    #[test]
    fn the_old_engine_spelling_is_migrated_in_place() {
        use forge_agent::client::Engine;

        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        put_raw_for_test(
            &db,
            "Personal",
            "forge",
            "cli-hand",
            br#"{"session_id":"old-id","engine":"default"}"#,
        )
        .expect("plant the old body");
        put_raw_for_test(
            &db,
            "Personal",
            "forge",
            "second-hand",
            br#"{"session_id":"old-id-two","engine":"default"}"#,
        )
        .expect("plant a second old body");
        // The finding itself, before the migration: the rows do not read.
        assert!(
            get(&db, "Personal", "forge", "cli-hand").is_err(),
            "an old `default` body must not decode, which is why the migration exists",
        );

        let rewritten = migrate_engine_spelling(&db).expect("the migration runs");
        assert_eq!(rewritten, 2, "every stale row is rewritten, not just the first");

        let read = get(&db, "Personal", "forge", "cli-hand")
            .expect("the migrated row reads")
            .expect("the row is there");
        assert_eq!(
            read.session_id.as_deref(),
            Some("old-id"),
            "the rest of the body survives the rewrite",
        );
        assert_eq!(read.engine, Some(Engine::Cli), "`default` meant the CLI, and now says so");
        assert_eq!(
            get(&db, "Personal", "forge", "second-hand")
                .expect("the second migrated row reads")
                .expect("the row is there")
                .engine,
            Some(Engine::Cli),
            "a per-row early return would leave this one unreadable",
        );

        // A second pass finds nothing, and a row already in the new
        // spelling keeps its exact bytes.
        put(&db, &record("Personal", "forge", "port-hand", Some("new-id"))).expect("write");
        let before = raw_for_test(&db, "Personal", "forge", "port-hand").expect("raw");
        assert_eq!(
            migrate_engine_spelling(&db).expect("second pass"),
            0,
            "nothing left to rewrite",
        );
        assert_eq!(
            raw_for_test(&db, "Personal", "forge", "port-hand").expect("raw"),
            before,
            "a row the migration had no business touching keeps its bytes",
        );
    }

    /// A row that is not JSON at all is left exactly as it was: the
    /// migration only understands the old engine word, and a corrupt body
    /// must not be rewritten or dropped by it.
    #[test]
    fn the_migration_leaves_a_corrupt_row_alone() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        put_raw_for_test(&db, "Personal", "forge", "stale", br#"{"engine":"default"}"#)
            .expect("plant the stale row");
        put_raw_for_test(&db, "Personal", "forge", "corrupt", b"{not json")
            .expect("plant the corrupt row");
        let corrupt_before = raw_for_test(&db, "Personal", "forge", "corrupt").expect("raw");

        assert_eq!(
            migrate_engine_spelling(&db).expect("the migration runs"),
            1,
            "only the stale row is rewritten",
        );
        assert_eq!(
            raw_for_test(&db, "Personal", "forge", "corrupt").expect("raw"),
            corrupt_before,
            "the corrupt row's bytes are untouched",
        );
    }

    /// The thread's own tree survives the store: written as spawned, read
    /// back whole; a row written before the field existed decodes as
    /// absent, which is the project's own directory.
    #[test]
    fn the_thread_cwd_round_trips_and_older_rows_stay_absent() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        let mut row = record("Personal", "forge", "nazar-hand", None);
        row.cwd = Some("/Users/someone/Projects/nazar".to_owned());
        put(&db, &row).expect("write");

        let read = get(&db, "Personal", "forge", "nazar-hand").expect("read").expect("row");
        assert_eq!(
            read.cwd,
            Some("/Users/someone/Projects/nazar".to_owned()),
            "the stored tree reads back whole"
        );

        let legacy = br#"{"session_id":null}"#;
        let decoded =
            decode("Personal", "forge", "old", legacy).expect("a legacy body still decodes");
        assert_eq!(decoded.cwd, None, "an absent tree stays absent, never an invented one");
    }

    /// The launchpad's row read answers whether the thread can start, and
    /// the tree it would start in is part of that: the projection carries
    /// the recorded cwd beside the gitness.
    #[test]
    fn the_row_index_carries_the_recorded_cwd() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        let mut row = record("Personal", "forge", "nazar-hand", Some("id-1"));
        row.cwd = Some("/Users/someone/Projects/nazar".to_owned());
        row.is_git_repo = Some(true);
        put(&db, &row).expect("write");

        let index = thread_row_index(&db).expect("read");
        let entry = index.iter().find(|entry| entry.label == "nazar-hand").expect("row");
        assert_eq!(
            entry.cwd.as_deref(),
            Some("/Users/someone/Projects/nazar"),
            "the launchpad composes the row's directory from this"
        );
    }

    /// The seat's state survives the store with its own wire spelling, and
    /// a row written before the field existed decodes as absent rather
    /// than as an invented state.
    #[test]
    fn the_seat_state_round_trips_and_old_rows_stay_absent() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        let mut row = record("Personal", "forge", "orchestrator", Some("id-1"));
        row.seat_state = Some(SeatState::Working);
        put(&db, &row).expect("write");

        let read = get(&db, "Personal", "forge", "orchestrator").expect("read").expect("row");
        assert_eq!(read.seat_state, Some(SeatState::Working), "the stored state reads back whole");
        let body: serde_json::Value = serde_json::from_slice(
            &raw_for_test(&db, "Personal", "forge", "orchestrator").expect("raw"),
        )
        .expect("the body is json");
        assert_eq!(
            body.get("seat_state").and_then(serde_json::Value::as_str),
            Some("working"),
            "the wire spelling is the state's own name, `working`: {body}",
        );

        let legacy = br#"{"session_id":null}"#;
        let decoded =
            decode("Personal", "forge", "old", legacy).expect("a legacy body still decodes");
        assert_eq!(
            decoded.seat_state, None,
            "an absent state stays absent until the migration seeds it"
        );
    }

    /// Only the state moves: a write that rebuilt the row from a partial
    /// record would drop the id, the charter and the kick, and the next
    /// boot would start a fresh session for a seat that had one.
    #[test]
    fn setting_the_seat_state_keeps_the_rows_other_fields() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let mut row = record("Personal", "forge", "steward", Some("id-1"));
        row.charter = Some("charter".to_owned());
        row.kick = Some("kick".to_owned());
        put(&db, &row).expect("write");

        assert!(
            set_seat_state(&db, "Personal", "forge", "steward", SeatState::Closed, false)
                .expect("set"),
            "an existing row takes the state",
        );
        let read = get(&db, "Personal", "forge", "steward").expect("read").expect("row");
        assert_eq!(read.seat_state, Some(SeatState::Closed));
        assert_eq!(read.session_id.as_deref(), Some("id-1"), "the occupant survives");
        assert_eq!(read.charter.as_deref(), Some("charter"), "and the charter");
        assert_eq!(read.kick.as_deref(), Some("kick"), "and the kick");

        assert!(
            !set_seat_state(&db, "Personal", "forge", "ghost", SeatState::Idle, false)
                .expect("set ghost"),
            "a row that is not there is not created",
        );
    }

    /// **A closed row stays closed against every write a torn-down task can
    /// still land**, and only a spawn that states it is opening the seat
    /// moves it. Without this, a buffered swap or a late settle reopens the
    /// project the user just shut, and the next boot reopens it for real.
    #[test]
    fn a_closed_row_moves_only_for_an_explicit_reopen() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let mut row = record("Personal", "forge", "orchestrator", Some("id-1"));
        row.seat_state = Some(SeatState::Closed);
        put(&db, &row).expect("write");

        for state in [SeatState::Idle, SeatState::Working, SeatState::Closed] {
            assert!(
                set_seat_state(&db, "Personal", "forge", "orchestrator", state, false)
                    .expect("write"),
                "the row is there to write",
            );
            assert_eq!(
                get(&db, "Personal", "forge", "orchestrator")
                    .expect("read")
                    .expect("row")
                    .seat_state,
                Some(SeatState::Closed),
                "a non-reopening write leaves {state:?} off a closed row",
            );
        }

        assert!(
            set_seat_state(&db, "Personal", "forge", "orchestrator", SeatState::Idle, true)
                .expect("reopen"),
            "the row is there to reopen",
        );
        assert_eq!(
            get(&db, "Personal", "forge", "orchestrator").expect("read").expect("row").seat_state,
            Some(SeatState::Idle),
            "an opening door reopens it",
        );
    }

    /// **A write for the state the row already holds leaves the stored bytes
    /// alone.** The unchanged early return skips the rewrite, so a
    /// non-canonical body is not re-serialised; a different state rewrites it.
    #[test]
    fn set_seat_state_leaves_an_unchanged_row_byte_identical() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let planted = br#"{"seat_state" : "working"}"#;
        put_raw_for_test(&db, "Personal", "forge", "steward", planted).expect("plant the row");

        assert!(
            set_seat_state(&db, "Personal", "forge", "steward", SeatState::Working, false)
                .expect("set"),
            "the row is there to write",
        );
        assert_eq!(
            raw_for_test(&db, "Personal", "forge", "steward").expect("raw"),
            planted.to_vec(),
            "an unchanged state does not re-serialise the row",
        );

        assert!(
            set_seat_state(&db, "Personal", "forge", "steward", SeatState::Idle, false)
                .expect("set"),
            "the row is there to write",
        );
        assert_ne!(
            raw_for_test(&db, "Personal", "forge", "steward").expect("raw"),
            planted.to_vec(),
            "a new state rewrites the bytes",
        );
        let read = get(&db, "Personal", "forge", "steward").expect("read").expect("row");
        assert_eq!(read.seat_state, Some(SeatState::Idle), "and decodes to the new state");
    }

    /// The first boot on this build seeds every row written before the
    /// field existed with `idle`, so the boot wave opens every project
    /// whose orchestrator ever spawned, once; explicit states are left alone and a
    /// second boot writes nothing.
    #[test]
    fn the_seat_state_migration_seeds_old_rows_once() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        put_raw_for_test(&db, "Personal", "forge", "orchestrator", br#"{"session_id":"id-1"}"#)
            .expect("plant a row of the shape the previous build wrote");
        let mut explicit = record("Personal", "forge", "steward", Some("id-2"));
        explicit.seat_state = Some(SeatState::Working);
        put(&db, &explicit).expect("write");

        assert_eq!(
            seed_seat_state(&db).expect("migrate"),
            1,
            "only the row without a state is seeded",
        );
        assert_eq!(
            get(&db, "Personal", "forge", "orchestrator").expect("read").expect("row").seat_state,
            Some(SeatState::Idle),
            "an old row reads as an open seat",
        );
        assert_eq!(
            get(&db, "Personal", "forge", "steward").expect("read").expect("row").seat_state,
            Some(SeatState::Working),
            "an explicit state is left alone",
        );
        assert_eq!(seed_seat_state(&db).expect("second boot"), 0, "the migration is idempotent");
    }

    /// The seat was working exactly when its row says so: a closed seat
    /// never is, an idle seat never is, and a row written before the
    /// field existed reads as parked.
    #[test]
    fn was_working_is_the_stored_working_state() {
        for (seat_state, expected) in [
            (None, false),
            (Some(SeatState::Idle), false),
            (Some(SeatState::Working), true),
            (Some(SeatState::Closed), false),
        ] {
            let mut row = record("Personal", "forge", "seat", None);
            row.seat_state = seat_state;
            assert_eq!(row.was_working(), expected, "seat_state {seat_state:?}");
        }
    }

    /// A row written before the working rename is rewritten once, so the
    /// strict enum reads it as Working and a later boot leaves it alone.
    #[test]
    fn the_seat_state_migration_rewrites_in_turn_to_working() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        put_raw_for_test(
            &db,
            "Personal",
            "forge",
            "orchestrator",
            br#"{"session_id":"id-1","seat_state":"in_turn"}"#,
        )
        .expect("plant a row of the shape the previous build wrote");
        put_raw_for_test(
            &db,
            "Personal",
            "forge",
            "untouched",
            br#"{"session_id":"id-2","seat_state":"idle"}"#,
        )
        .expect("plant a row the pass must leave alone");
        let untouched_before = raw_for_test(&db, "Personal", "forge", "untouched").expect("raw");
        assert!(
            get(&db, "Personal", "forge", "orchestrator").is_err(),
            "an old `in_turn` body must not decode, which is why the migration exists",
        );

        assert_eq!(
            migrate_seat_state_spelling(&db).expect("migrate"),
            1,
            "the old spelling is rewritten",
        );
        let migrated = get(&db, "Personal", "forge", "orchestrator").expect("read").expect("row");
        assert_eq!(
            migrated.seat_state,
            Some(SeatState::Working),
            "an old in-flight row reads as Working"
        );
        assert_eq!(
            migrated.session_id.as_deref(),
            Some("id-1"),
            "the migration keeps the row's other fields",
        );
        assert_eq!(
            raw_for_test(&db, "Personal", "forge", "untouched").expect("raw"),
            untouched_before,
            "a row that needs no rewrite keeps its exact bytes",
        );
        assert_eq!(
            migrate_seat_state_spelling(&db).expect("second boot"),
            0,
            "the migration is idempotent",
        );
    }

    /// The three additions the thread registry needs: a project's rows
    /// list, a field merge that leaves an absent field alone, and a
    /// delete that reports whether it removed anything.
    #[test]
    fn list_update_and_delete_are_scoped_to_the_row() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let mut steward = record("Personal", "forge", "steward", Some("id-1"));
        steward.charter = Some("charter".to_owned());
        put(&db, &steward).expect("put steward");
        put(&db, &record("Personal", "forge", "orchestrator", Some("id-2")))
            .expect("put orchestrator");
        put(&db, &record("Personal", "other", "steward", None)).expect("put elsewhere");

        assert_eq!(
            list_for_project(&db, "Personal", "forge").expect("list").len(),
            2,
            "a project's rows are scoped by org and project",
        );
        assert_eq!(list_all(&db).expect("list all").len(), 3, "and the whole table lists");

        assert!(
            update(&db, &record_fields("Personal", "forge", "steward", None, Some("new kick")))
                .expect("update"),
            "an existing row updates",
        );
        let updated = get(&db, "Personal", "forge", "steward").expect("get").expect("row");
        assert_eq!(updated.kick.as_deref(), Some("new kick"), "the supplied field lands");
        assert_eq!(
            updated.session_id.as_deref(),
            Some("id-1"),
            "and an absent field keeps its stored value",
        );
        assert_eq!(updated.charter.as_deref(), Some("charter"), "including the charter");

        assert!(
            !update(&db, &record_fields("Personal", "forge", "ghost", None, Some("k")))
                .expect("update ghost"),
            "an absent row is not created",
        );
        assert!(get(&db, "Personal", "forge", "ghost").expect("get").is_none());

        assert!(delete(&db, "Personal", "forge", "steward").expect("delete"));
        assert!(get(&db, "Personal", "forge", "steward").expect("get").is_none());
        assert!(
            !delete(&db, "Personal", "forge", "steward").expect("delete again"),
            "a second delete reports nothing removed",
        );
        assert!(
            get(&db, "Personal", "other", "steward").expect("get").is_some(),
            "deleting one project's row leaves another's alone",
        );
    }

    /// A row whose value will not decode is skipped, not fatal: the key
    /// alone stays readable, so `list_all` reports the rest.
    #[test]
    fn list_all_skips_an_undecodable_row() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        put(&db, &record("Personal", "forge", "orchestrator", Some("id-1"))).expect("put");
        put_raw_for_test(&db, "Personal", "forge", "corrupt", b"not a record")
            .expect("plant the undecodable row");

        let rows = list_all(&db).expect("list tolerates the corrupt blob");
        assert_eq!(rows.len(), 1, "the good row survives a corrupt sibling");
        assert_eq!(rows[0].label, "orchestrator");
    }

    /// `thread_row_index` reads a row without its body, and reports exactly
    /// the rows `list_all` reports. An undecodable body is skipped by both,
    /// which is what keeps the launchpad offering only what the boot wave
    /// would start: a row the wave skips but the picker draws is a thread
    /// nothing can bring back.
    ///
    /// It also has to read the same fields the launchpad decides off, and
    /// treat a blank id as absence the way `decode` does.
    #[test]
    fn thread_row_index_reports_what_the_wave_reads_without_the_row_body() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        put(&db, &record("Personal", "forge", "orchestrator", Some("id-1"))).expect("put");
        let mut listed = record("Personal", "forge", "thread", Some("id-2"));
        listed.is_git_repo = Some(true);
        put(&db, &listed).expect("put");
        put(&db, &record("Personal", "forge", "blank", Some(""))).expect("put");
        put_raw_for_test(&db, "Personal", "forge", "corrupt", b"not a record")
            .expect("plant the undecodable row");

        let rows = thread_row_index(&db).expect("the index reads the key and two fields");
        let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["blank", "orchestrator", "thread"],
            "an undecodable body is skipped, exactly as `list_all` skips it - offering it \
             would draw a thread the boot wave never starts",
        );
        let thread = rows.iter().find(|row| row.label == "thread").expect("the thread row");
        assert_eq!(thread.session_id.as_deref(), Some("id-2"), "the stored id is projected");
        assert_eq!(
            thread.is_git_repo,
            Some(true),
            "and so is the gitness the launchpad decides off",
        );
        let blank = rows.iter().find(|row| row.label == "blank").expect("the blank-id row");
        assert_eq!(
            blank.session_id, None,
            "a blank id is absence, not an id - a launchpad reading it as real would call \
             the row a resume",
        );
    }

    /// `update` merges a field it was given and leaves one it was not, and
    /// the gitness flag is no exception. Only a spawn supplies it today, so
    /// this pins the arm rather than a caller: an arm nothing exercises is
    /// one that silently stops merging.
    #[test]
    fn update_merges_the_gitness_flag_and_leaves_an_absent_one_alone() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        put(&db, &record("Personal", "forge", "thread", Some("id"))).expect("put");

        let mut supplied = record("Personal", "forge", "thread", None);
        supplied.is_git_repo = Some(true);
        assert!(update(&db, &supplied).expect("update"), "the row exists to merge onto");
        assert_eq!(
            get(&db, "Personal", "forge", "thread").expect("get").and_then(|row| row.is_git_repo),
            Some(true),
            "a supplied gitness merges onto the row",
        );

        let blank = record("Personal", "forge", "thread", None);
        assert!(update(&db, &blank).expect("update"));
        assert_eq!(
            get(&db, "Personal", "forge", "thread").expect("get").and_then(|row| row.is_git_repo),
            Some(true),
            "and an absent one leaves the stored value alone",
        );
    }

    /// An empty id is absence, not an id: a blank is not an answer a
    /// spawn can resume onto.
    #[test]
    fn an_empty_session_id_is_absent() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        put(&db, &record("Personal", "forge", "orchestrator", Some(""))).expect("put");
        assert_eq!(
            get(&db, "Personal", "forge", "orchestrator")
                .expect("get")
                .and_then(|row| row.session_id),
            None,
        );
    }

    /// The row's identity is its key and only its key: a body carrying a
    /// second copy is a second answer to the same question, and the two
    /// can disagree.
    #[test]
    fn the_identity_is_the_key_and_is_not_repeated_in_the_body() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        let mut row = record("Personal", "forge", "steward", Some("id-1"));
        row.charter = Some("charter".to_owned());
        put(&db, &row).expect("put");

        let raw = raw_for_test(&db, "Personal", "forge", "steward").expect("read the stored bytes");
        let body: serde_json::Value = serde_json::from_slice(&raw).expect("the body is json");
        for field in ["org", "project", "label"] {
            assert!(
                body.get(field).is_none(),
                "the key carries {field}, so the body must not restate it: {body}",
            );
        }
        assert_eq!(
            body.get("charter").and_then(serde_json::Value::as_str),
            Some("charter"),
            "the fields that belong to the body are still written there: {body}",
        );
    }

    /// A row written before this change carries the identity in its body.
    /// It still reads, and every reader takes the identity from the key -
    /// including when the body disagrees, which is the disagreement the
    /// duplicate copy made possible.
    #[test]
    fn a_legacy_body_reads_back_under_its_key() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        put_raw_for_test(
            &db,
            "Personal",
            "forge",
            "steward",
            br#"{"org":"Elsewhere","project":"elsewhere","label":"ghost","session_id":"id-1","charter":"c"}"#,
        )
        .expect("plant a row of the shape the previous build wrote");

        let row = get(&db, "Personal", "forge", "steward")
            .expect("a legacy body decodes")
            .expect("the row is there");
        assert_eq!(row.org, "Personal", "the key names the row's org, not its stale body");
        assert_eq!(row.project, "forge", "the key names the row's project, not its stale body");
        assert_eq!(row.label, "steward", "and its label");
        assert_eq!(row.session_id.as_deref(), Some("id-1"), "the body's own fields still decode");
        assert_eq!(row.charter.as_deref(), Some("c"), "including the charter");

        assert_eq!(
            list_for_project(&db, "Personal", "forge").expect("list").len(),
            1,
            "the row lists under the project its key names",
        );
        assert!(
            list_for_project(&db, "Personal", "elsewhere").expect("list").is_empty(),
            "and not under the one its stale body names",
        );
        let index = thread_row_index(&db).expect("the key-only reader reads it");
        assert_eq!(
            index
                .iter()
                .map(|row| (row.org.as_str(), row.project.as_str(), row.label.as_str()))
                .collect::<Vec<_>>(),
            vec![("Personal", "forge", "steward")],
            "the launcher's reader takes the identity from the key too",
        );
    }
}
