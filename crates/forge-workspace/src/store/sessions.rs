//! Session identity on the redb `sessions` table.
//!
//! One row per `(org, project, label)`, holding the `claude` session id
//! forge spawns or resumes that session under. The label carries the
//! role: [`ORCHESTRATOR_LABEL`] for a project's orchestrator, the thread's own label
//! otherwise, so no separate kind column is needed. The value is stored
//! as serde-json and the thread-only fields are absent on an orchestrator's row.
//!
//! A thread row written by [`migrate_from_dynamic_workers`] gets its
//! spawn args from `dynamic_workers`, which never stored an id. A thread
//! that has no row yet therefore starts fresh under a newly minted id; one
//! that already has a row keeps the occupant that row names.

use anyhow::Context;
use redb::{ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

use super::Db;
use super::dynamic_workers;

const SESSIONS: TableDefinition<(&str, &str, &str), &[u8]> = TableDefinition::new("sessions");

/// The label a project's orchestrator is stored under. A thread stores its own
/// label, so the label alone says which role holds the row.
pub const ORCHESTRATOR_LABEL: &str = "orchestrator";

/// What a seat was doing when forge last had a say: whether it is open at
/// all, and whether a turn was in flight. The boot wave reads it to reopen
/// the seats that were open and kick only the ones whose turn was cut off.
///
/// A thread is never `closed` by this model; its row reading `closed` or
/// absent is treated as `idle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatState {
    /// The seat is not open: the close door took it, and a bare boot
    /// leaves it shut. Naming the project opens it again.
    Closed,
    /// Open with a turn in flight. A boot resumes this seat and hands it
    /// the restart note.
    InTurn,
    /// Open with no turn in flight. A boot resumes it and hands it nothing.
    Idle,
}

impl SeatState {
    /// Whether a bare boot reopens this seat.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Idle | Self::InTurn)
    }
}

/// One session's identity, plus the thread fields a re-spawn needs.
/// `session_id` is absent on a thread row the sweep creates, because
/// `dynamic_workers` never stored one; every other field is thread-only,
/// so an orchestrator's row carries none of them.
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
    /// Whether the seat is open and whether a turn was in flight. `None`
    /// is a row written before the field existed; the boot migration seeds
    /// those `Idle` once, so from then on the state is explicit.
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
#[cfg(test)]
pub(crate) fn raw_for_test(
    db: &Db,
    org: &str,
    project: &str,
    label: &str,
) -> anyhow::Result<Vec<u8>> {
    let txn = db.database().begin_read()?;
    let table = txn.open_table(SESSIONS)?;
    let value = table.get((org, project, label))?.expect("the row is there");
    Ok(value.value().to_vec())
}

/// Write raw bytes at a row, so a test can plant a record that will not
/// decode. Test-only: every production write goes through [`put`].
#[cfg(test)]
pub(crate) fn put_raw_for_test(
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

/// What a sweep of `dynamic_workers` accounted for. The retired table is
/// only safe to drop when [`Self::drained`], and everything else holds it
/// for a later boot.
pub struct SweepOutcome {
    /// Rows copied into `sessions` and removed from the retired table.
    pub moved: usize,
    /// Rows left where they are: no configured project carries their
    /// key, so they cannot be keyed by `(org, project, label)`.
    pub unkeyable: usize,
    /// Rows the retired table held when the sweep looked.
    pub rows: usize,
}

impl SweepOutcome {
    /// Nothing is left in the retired table: every row it held was
    /// copied, so dropping it loses nothing. An unkeyable row counts as
    /// not drained by construction - it is in `rows` and not in `moved` -
    /// and a later boot retries it, which is what the hold is for.
    pub fn drained(&self) -> bool {
        self.moved == self.rows
    }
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
/// Non-fatal at the call site, like the sibling sweep: a failure leaves the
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
            *engine = serde_json::Value::String("cli".to_owned());
            let bytes = serde_json::to_vec(&body).context("encode the migrated session record")?;
            let (org, project, label) = key.value();
            stale.push(((org.to_owned(), project.to_owned(), label.to_owned()), bytes));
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
            table.insert((org.as_str(), project.as_str(), label.as_str()), bytes.as_slice())?;
        }
    }
    txn.commit()?;
    Ok(stale.len())
}

/// Move any `dynamic_workers` rows onto `sessions`, and take each one out
/// of the retired table as it lands.
///
/// A thread's persisted row carries no id, so the session it names starts
/// fresh under a newly minted one rather than resuming. An existing
/// `sessions` row for the same `(org, project, label)` keeps its id: this
/// merges the spawn args onto it, which is the only place they exist for a
/// thread spawned by the release that wrote `sessions` ids and
/// `dynamic_workers` args.
///
/// A thread whose project the config no longer names cannot be keyed by
/// `(org, project, label)`: it is left where it is, warned rather than
/// dropped silently, and it holds the table for a later boot.
///
/// Both halves are idempotent, so a boot interrupted between the copy and
/// the removal simply repeats the copy.
pub fn migrate_from_dynamic_workers(
    db: &Db,
    projects: &[ProjectIdentity],
) -> anyhow::Result<SweepOutcome> {
    // What the table HOLDS, not what decoded. An entry whose value will
    // not decode is skipped by the loop below and can never be moved, so
    // counting the decoded rows would call a table with an unreadable
    // entry drained and let the caller drop it.
    let rows = dynamic_workers::count(db)?;
    let threads = dynamic_workers::list_all(db)?;
    let mut moved = 0;
    let mut unkeyable = 0;
    for thread in &threads {
        let Some(project) = projects.iter().find(|p| p.key == thread.project_key) else {
            tracing::warn!(
                target: "forge_workspace::store::sessions",
                project_key = %thread.project_key,
                label = %thread.label,
                "no configured project for this thread's key; leaving its row in \
                 dynamic_workers",
            );
            unkeyable += 1;
            continue;
        };
        let fields = SessionRecord {
            org: project.org.clone(),
            project: project.name.clone(),
            label: thread.label.clone(),
            session_id: None,
            charter: Some(thread.charter.clone()),
            kick: thread.kick.clone(),
            resume_kick: thread.resume_kick.clone(),
            interactive: Some(thread.interactive),
            // The seat-state migration in the same boot seeds it; a newly
            // moved row is idle until its thread's first turn.
            seat_state: None,
            is_git_repo: None,
            // Nor a family selection; absent means every family.
            mcp_families: None,
            // Nor a tree of its own: the retired table never held one.
            cwd: None,
            // Nor an engine: the retired table never held one either.
            engine: None,
        };
        // An existing row is the id-bearing one: merge onto it so the
        // occupant it names survives. `update` leaves an absent field at
        // its stored value, and it reports whether there was a row to
        // merge onto.
        if !update(db, &fields)? {
            put(db, &fields)?;
        }
        dynamic_workers::delete(db, &thread.project_key, &thread.label)?;
        moved += 1;
    }
    if moved > 0 {
        tracing::info!(
            target: "forge_workspace::store::sessions",
            rows = moved,
            "moved persisted threads onto the sessions table and out of the retired one",
        );
    }
    Ok(SweepOutcome { moved, unkeyable, rows })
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
                    target: "forge_workspace::store::sessions",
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

/// Move the row at `(org, project, label)` to `state`, keeping every other
/// field.
///
/// **`Closed` is authoritative.** Unless `reopen` states that an opening
/// door asked for the seat, a write leaves a closed row closed: the task a
/// close tore down can still drain a queued `/resume` or translate a
/// `Result`, and one of those writes landing would reopen a project the
/// user shut. Returns whether a row existed; a row that is not there is
/// not created, because the state describes an occupant the row names.
pub fn set_seat_state(
    db: &Db,
    org: &str,
    project: &str,
    label: &str,
    state: SeatState,
    reopen: bool,
) -> anyhow::Result<bool> {
    let Some(mut record) = get(db, org, project, label)? else { return Ok(false) };
    if record.seat_state == Some(state) {
        return Ok(true);
    }
    if !reopen && record.seat_state == Some(SeatState::Closed) {
        return Ok(true);
    }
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

    fn thread(project: &str, label: &str, interactive: bool) -> dynamic_workers::DynamicThread {
        dynamic_workers::DynamicThread {
            project_key: project.to_owned(),
            label: label.to_owned(),
            charter: format!("charter for {label}"),
            kick: Some(format!("kick for {label}")),
            resume_kick: Some(format!("resume kick for {label}")),
            interactive,
        }
    }

    fn project(key: &str, org: &str, name: &str) -> ProjectIdentity {
        ProjectIdentity { key: key.to_owned(), org: org.to_owned(), name: name.to_owned() }
    }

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
        row.seat_state = Some(SeatState::InTurn);
        put(&db, &row).expect("write");

        let read = get(&db, "Personal", "forge", "orchestrator").expect("read").expect("row");
        assert_eq!(read.seat_state, Some(SeatState::InTurn), "the stored state reads back whole");
        let body: serde_json::Value = serde_json::from_slice(
            &raw_for_test(&db, "Personal", "forge", "orchestrator").expect("raw"),
        )
        .expect("the body is json");
        assert_eq!(
            body.get("seat_state").and_then(serde_json::Value::as_str),
            Some("in_turn"),
            "the wire spelling is the state's own name: {body}",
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

        for state in [SeatState::Idle, SeatState::InTurn, SeatState::Closed] {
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
        explicit.seat_state = Some(SeatState::InTurn);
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
            Some(SeatState::InTurn),
            "an explicit state is left alone",
        );
        assert_eq!(seed_seat_state(&db).expect("second boot"), 0, "the migration is idempotent");
    }

    /// The first boot after this table exists is the migration: every
    /// persisted thread crosses over with its fields, and its id is left
    /// empty because `dynamic_workers` never stored one - so the session
    /// it names starts fresh rather than resuming.
    #[test]
    fn the_first_open_copies_the_persisted_threads_over_once() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        dynamic_workers::insert_for_test(&db, &thread("proj-a", "steward", true))
            .expect("seed steward");
        dynamic_workers::insert_for_test(&db, &thread("proj-a", "quartermaster", false))
            .expect("seed quartermaster");

        let projects = [project("proj-a", "Personal", "forge")];
        let outcome = migrate_from_dynamic_workers(&db, &projects).expect("migrate");
        assert_eq!(outcome.moved, 2, "both persisted threads cross over");
        assert!(outcome.drained(), "and nothing is left in the retired table");

        let steward = get(&db, "Personal", "forge", "steward").expect("read").expect("steward row");
        assert_eq!(
            steward,
            SessionRecord {
                org: "Personal".to_owned(),
                project: "forge".to_owned(),
                label: "steward".to_owned(),
                session_id: None,
                charter: Some("charter for steward".to_owned()),
                kick: Some("kick for steward".to_owned()),
                resume_kick: Some("resume kick for steward".to_owned()),
                interactive: Some(true),
                seat_state: None,
                // The retired table never held it; the spawn probes and
                // records it on the thread's next spawn.
                is_git_repo: None,
                // Neither did it hold a family selection; absent means
                // every family.
                mcp_families: None,
                // Nor a tree of its own; absent is the project root.
                cwd: None,
                // Nor an engine.
                engine: None,
            },
            "the row carries the thread's fields and no id",
        );

        let second = migrate_from_dynamic_workers(&db, &projects).expect("second boot");
        assert_eq!(second.moved, 0, "a second boot copies nothing");
        assert!(
            second.drained(),
            "and it is a clean drain: the first sweep took every row with it, so the table is \
             empty and the caller may drop it",
        );
        assert!(
            get(&db, "Personal", "forge", "quartermaster").expect("read").is_some(),
            "and leaves the rows it copied where they were",
        );
    }

    /// A project the config no longer names cannot be keyed by
    /// `(org, project, label)`. Its thread is left where it is - the
    /// `dynamic_workers` read path is untouched in this change - and the
    /// boot carries on rather than failing over one orphan.
    #[test]
    fn a_thread_whose_project_is_no_longer_configured_is_left_behind() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        dynamic_workers::insert_for_test(&db, &thread("proj-gone", "steward", false))
            .expect("seed");

        let outcome = migrate_from_dynamic_workers(&db, &[project("proj-a", "Personal", "forge")])
            .expect("migrate");
        assert_eq!(outcome.moved, 0, "a thread with no configured project is not copied");
        assert_eq!(outcome.unkeyable, 1, "and it is counted as left behind rather than dropped");
        assert!(
            !outcome.drained(),
            "so the retired table is not safe to drop: its row exists nowhere else",
        );
        assert!(get(&db, "Personal", "forge", "steward").expect("read").is_none());
        assert_eq!(
            dynamic_workers::list_all(&db).expect("list threads").len(),
            1,
            "its row is still where it was",
        );
    }

    /// A row written before this table existed has a NULL id, and a row
    /// a spawn has since filled carries one: both decode, so a store
    /// written by the previous build is readable rather than skipped.
    #[test]
    fn a_row_without_an_id_and_one_with_it_both_round_trip() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        put(&db, &record("Personal", "forge", "orchestrator", Some("id-1")))
            .expect("put orchestrator");
        put(&db, &record("Personal", "forge", "steward", None)).expect("put thread");

        assert_eq!(
            get(&db, "Personal", "forge", "orchestrator")
                .expect("get")
                .and_then(|row| row.session_id),
            Some("id-1".to_owned()),
        );
        assert_eq!(
            get(&db, "Personal", "forge", "steward").expect("get").map(|row| row.session_id),
            Some(None)
        );
        assert_eq!(get(&db, "Personal", "forge", "ghost").expect("get"), None);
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

    /// An entry whose value will not decode cannot be moved, so the sweep
    /// must not report a clean drain while one is there - the drop that
    /// follows would destroy it, and it exists nowhere else. The row count
    /// therefore comes from the table, not from the rows that decoded.
    #[test]
    fn a_table_holding_an_undecodable_entry_is_never_reported_as_drained() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        dynamic_workers::insert_for_test(&db, &thread("proj-a", "steward", false))
            .expect("seed steward");
        dynamic_workers::put_raw_for_test(&db, "proj-a", "unreadable", b"not a thread")
            .expect("plant a retired row that will not decode");

        let projects = [project("proj-a", "Personal", "forge")];
        let outcome = migrate_from_dynamic_workers(&db, &projects).expect("migrate");
        assert_eq!(outcome.moved, 1, "the readable row crosses over");
        assert_eq!(outcome.rows, 2, "and the count is what the table holds, not what decoded");
        assert!(
            !outcome.drained(),
            "so the caller must not drop a table still holding an entry nothing else has",
        );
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
