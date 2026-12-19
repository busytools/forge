//! Durable task persistence on the redb `tasks` table.
//!
//! The whole [`Task`] record is stored as serde-json keyed by its
//! project and id - no field schema on disk, so a type change needs no
//! table migration. Machine-local, like the crons beside it.

use anyhow::Context;
use forge_primitives::tasks::{Estimate, LinkKind, Task, TaskId, TaskLink, TaskStatus, Waiting};
use redb::{ReadableTable, TableDefinition};

use super::Db;

const TASKS: TableDefinition<&str, &[u8]> = TableDefinition::new("tasks");

/// The stored shape: [`Task`] plus the two spellings earlier versions
/// wrote - `artifact` as a bare string, and `blocked` as a status. Reads
/// go through here so a legacy row loads as the record it meant rather
/// than failing the whole set.
#[derive(serde::Deserialize)]
struct TaskRecord {
    id: forge_primitives::tasks::TaskId,
    project_name: String,
    subject: String,
    #[serde(default)]
    active_form: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    status: RecordStatus,
    #[serde(default)]
    owner: Option<forge_primitives::SessionSlot>,
    #[serde(default)]
    parent: Option<forge_primitives::tasks::TaskId>,
    #[serde(default)]
    waiting_on: Option<RecordWaiting>,
    #[serde(default)]
    estimate: Option<RecordEstimate>,
    #[serde(default)]
    rank: Option<i64>,
    #[serde(default)]
    verify: Option<forge_primitives::tasks::Verify>,
    #[serde(default)]
    attested: Option<forge_primitives::tasks::Attestation>,
    #[serde(default)]
    reserved: Option<forge_primitives::tasks::ReservedBy>,
    #[serde(default)]
    links: Vec<TaskLink>,
    #[serde(default)]
    evidence: Option<forge_primitives::tasks::Evidence>,
    #[serde(default)]
    kind: forge_primitives::tasks::TaskKind,
    #[serde(default)]
    cadence: Option<Estimate>,
    #[serde(default, alias = "decision")]
    request: Option<forge_primitives::tasks::Request>,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    archived_at: Option<std::time::SystemTime>,
    created_at: std::time::SystemTime,
    updated_at: std::time::SystemTime,
    #[serde(default)]
    artifact: Option<String>,
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum RecordStatus {
    Pending,
    InProgress,
    Waiting,
    Completed,
    Failed,
    Canceled,
    /// The old spelling: a wait whose reason was never stated.
    Blocked,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum RecordEstimate {
    /// The old shape: free words, parsed on read.
    Words(String),
    Parsed(Estimate),
}

/// A stored wait's blocker field: the current array, or the legacy single id
/// or null an earlier writer left. Decoded only here; writes emit the array.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum RecordOn {
    One(forge_primitives::tasks::TaskId),
    Many(Vec<forge_primitives::tasks::TaskId>),
}

/// A stored wait record, decoded into the current `Waiting` shape.
#[derive(serde::Deserialize)]
struct RecordWaiting {
    #[serde(default)]
    kind: Option<forge_primitives::tasks::WaitingKind>,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    question: Option<String>,
    #[serde(default)]
    on: Option<RecordOn>,
    #[serde(default)]
    verification: bool,
    #[serde(default)]
    parked: bool,
    #[serde(default)]
    replan: bool,
    #[serde(default)]
    since: Option<std::time::SystemTime>,
    #[serde(default)]
    raised_at: Option<std::time::SystemTime>,
    #[serde(default)]
    due: Option<forge_primitives::tasks::Deadline>,
    #[serde(default)]
    acknowledged_at: Option<std::time::SystemTime>,
    #[serde(default)]
    snoozed: Option<forge_primitives::tasks::Snooze>,
    #[serde(default)]
    expired_at: Option<std::time::SystemTime>,
}

impl RecordWaiting {
    fn into_waiting(self) -> Waiting {
        let mut on: Vec<forge_primitives::tasks::TaskId> = match self.on {
            None => Vec::new(),
            Some(RecordOn::One(id)) => vec![id],
            Some(RecordOn::Many(ids)) => ids,
        };
        on.sort();
        on.dedup();
        Waiting {
            kind: self.kind,
            detail: self.detail,
            question: self.question,
            on,
            verification: self.verification,
            parked: self.parked,
            replan: self.replan,
            since: self.since,
            raised_at: self.raised_at,
            due: self.due,
            acknowledged_at: self.acknowledged_at,
            snoozed: self.snoozed,
            expired_at: self.expired_at,
        }
    }
}

impl TaskRecord {
    fn into_task(self) -> Task {
        let blocked = matches!(self.status, RecordStatus::Blocked);
        let status = match self.status {
            RecordStatus::Pending => TaskStatus::Pending,
            RecordStatus::InProgress => TaskStatus::InProgress,
            RecordStatus::Waiting | RecordStatus::Blocked => TaskStatus::Waiting,
            RecordStatus::Completed => TaskStatus::Completed,
            RecordStatus::Failed => TaskStatus::Failed,
            RecordStatus::Canceled => TaskStatus::Canceled,
        };
        let mut links = self.links;
        if let Some(artifact) = &self.artifact
            && !links.iter().any(|l| l.target == *artifact)
        {
            links.push(TaskLink {
                kind: LinkKind::for_target(artifact),
                label: None,
                target: artifact.clone(),
                state: None,
                last_check: None,
                added_at: self.created_at,
            });
        }
        Task {
            id: self.id,
            project_name: self.project_name,
            subject: self.subject,
            active_form: self.active_form,
            detail: self.detail,
            status,
            kind: self.kind,
            owner: self.owner,
            parent: self.parent,
            request: self.request,
            waiting_on: if blocked {
                // The migration's unstated wait: the board draws it as a
                // miss, which is what an old blocked row was.
                Some(Waiting {
                    kind: None,
                    detail: None,
                    question: None,
                    on: Vec::new(),
                    verification: false,
                    parked: false,
                    replan: false,
                    since: None,
                    raised_at: None,
                    due: None,
                    acknowledged_at: None,
                    snoozed: None,
                    expired_at: None,
                })
            } else {
                self.waiting_on.map(RecordWaiting::into_waiting)
            },
            estimate: self.estimate.map(|estimate| match estimate {
                // Words the grammar cannot read keep their text and carry
                // no seconds, which the board reads as no estimate rather
                // than inventing one.
                RecordEstimate::Words(words) => {
                    Estimate::parse(&words).unwrap_or(Estimate { secs: 0, words })
                }
                RecordEstimate::Parsed(parsed) => parsed,
            }),
            cadence: self.cadence,
            rank: self.rank,
            verify: self.verify,
            attested: self.attested,
            reserved: self.reserved,
            links,
            evidence: self.evidence,
            version: self.version,
            archived_at: self.archived_at,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// The row key for a task: its project as well as its id, separated by a
/// NUL a project name cannot carry.
fn row_key(task: &Task) -> String {
    row_key_for(&task.project_name, &task.id)
}

/// The row key for a project and id, the pair [`row_key`] joins.
fn row_key_for(project_name: &str, id: &TaskId) -> String {
    format!("{project_name}\u{0}{}", id.as_str())
}

/// Decode one persisted row through the record seam, so live and archived
/// rows share every legacy spelling's handling.
pub(super) fn decode_record(bytes: &[u8]) -> Result<Task, serde_json::Error> {
    serde_json::from_slice::<TaskRecord>(bytes).map(TaskRecord::into_task)
}

/// Every persisted task.
pub fn list(db: &Db) -> anyhow::Result<Vec<Task>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(TASKS) {
        Ok(t) => t,
        // A fresh database has no table until the first write; an absent
        // table is an empty list, not an error.
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in table.iter()? {
        let (key, value) = entry?;
        match decode_record(value.value()) {
            Ok(task) => out.push(task),
            // One undecodable record (schema drift, a corrupt blob) must not
            // wipe the rest of the durable set - skip it and warn.
            Err(err) => tracing::warn!(
                target: "forge_workspace::store::tasks",
                row = %key.value(),
                error = %err,
                "skipping task record that failed to decode",
            ),
        }
    }
    Ok(out)
}

/// Persist one task, replacing any prior record for its project and id.
/// One write txn per row, so a write can only touch the row it names.
pub fn upsert(db: &Db, task: &Task) -> anyhow::Result<()> {
    let txn = db.database().begin_write()?;
    upsert_in(&txn, task)?;
    txn.commit()?;
    Ok(())
}

/// Insert `task` in a caller-opened transaction, so a row can ride a
/// larger atomic write (a chase's park lands with the ask that names it).
pub(crate) fn upsert_in(txn: &redb::WriteTransaction, task: &Task) -> anyhow::Result<()> {
    let value = serde_json::to_vec(task).context("serialize task")?;
    let mut table = txn.open_table(TASKS)?;
    table.insert(row_key(task).as_str(), value.as_slice())?;
    Ok(())
}

/// Delete a task by project and id. Returns whether a record existed.
pub fn delete(db: &Db, project_name: &str, id: &TaskId) -> anyhow::Result<bool> {
    let key = row_key_for(project_name, id);
    let txn = db.database().begin_write()?;
    let existed = {
        let mut table = txn.open_table(TASKS)?;
        table.remove(key.as_str())?.is_some()
    };
    txn.commit()?;
    Ok(existed)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use forge_primitives::tasks::{TaskId, TaskStatus};
    use tempfile::tempdir;

    fn open_db(dir: &Path) -> Db {
        Db::open(&dir.join("db.redb")).expect("open db")
    }

    fn sample_task(id: &str, project: &str) -> Task {
        Task {
            id: TaskId::from(id),
            project_name: project.to_owned(),
            subject: format!("subject {id}"),
            active_form: None,
            detail: None,
            status: TaskStatus::Pending,
            kind: forge_primitives::tasks::TaskKind::Finite,
            owner: None,
            parent: None,
            waiting_on: None,
            request: None,
            estimate: None,
            cadence: None,
            rank: None,
            verify: None,
            attested: None,
            reserved: None,
            links: Vec::new(),
            evidence: None,
            version: 0,
            archived_at: None,
            created_at: std::time::SystemTime::UNIX_EPOCH,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    /// **A deadline stored before the period existed still decodes and
    /// lists.** The field is additive: a row whose due has no period reads
    /// with the deadline intact and no period, so an upgrade never drops a
    /// wait's deadline or refuses the row.
    #[test]
    fn a_legacy_due_without_a_period_decodes_and_lists() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        let mut task = sample_task("t-1", "forge");
        task.waiting_on = Some(forge_primitives::tasks::Waiting {
            kind: Some(forge_primitives::tasks::WaitingKind::User),
            detail: Some("sign this off".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: Some(forge_primitives::tasks::Deadline {
                at: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5_000),
                default: forge_primitives::tasks::DefaultIfIgnored::Escalate,
                ran_at: None,
                period_secs: Some(1_800),
            }),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(std::time::SystemTime::UNIX_EPOCH),
            raised_at: None,
        });
        // The bytes a writer before the field would have left.
        let mut json = serde_json::to_value(&task).expect("serialize");
        json.pointer_mut("/waiting_on/due")
            .and_then(serde_json::Value::as_object_mut)
            .expect("the due object")
            .remove("period_secs");
        let bytes = serde_json::to_vec(&json).expect("bytes");
        {
            let txn = db.database().begin_write().expect("write");
            {
                let mut table = txn.open_table(TASKS).expect("table");
                table.insert(row_key(&task).as_str(), bytes.as_slice()).expect("insert");
            }
            txn.commit().expect("commit");
        }

        let read = list(&db).expect("list");
        assert_eq!(read.len(), 1, "the legacy row lists");
        let due = read[0]
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due)
            .expect("the deadline survives the decode");
        assert_eq!(due.period_secs, None, "the absent field reads as no period");
        assert_eq!(
            due.default,
            forge_primitives::tasks::DefaultIfIgnored::Escalate,
            "with its default intact",
        );
    }

    #[test]
    fn tasks_are_scoped_by_project() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        let forge_task = sample_task("t-1", "forge");
        let other_task = sample_task("t-2", "other");
        upsert(&db, &forge_task).expect("write forge's");
        upsert(&db, &other_task).expect("write the other project's");
        let read = list(&db).expect("list");
        assert_eq!(read.len(), 2, "both projects' tasks are stored");
        assert!(
            read.iter().any(|t| t.project_name == "forge" && t.id == TaskId::from("t-1")),
            "the forge task is stored under its own project",
        );
    }

    #[test]
    fn the_same_id_in_two_projects_stores_two_rows() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        upsert(&db, &sample_task("t-1", "forge")).expect("write forge's");
        upsert(&db, &sample_task("t-1", "other")).expect("write the other project's");
        let read = list(&db).expect("list");
        assert_eq!(read.len(), 2, "one project's row cannot overwrite another's on a shared id");
    }

    /// A delete removes the row it names and nothing else: the project is
    /// half the key, so the same id under another project is a different
    /// row, and the named one is gone from the store rather than only from
    /// memory - a row left in redb comes back on the next boot.
    #[test]
    fn a_delete_drops_only_the_named_row() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        upsert(&db, &sample_task("t-1", "forge")).expect("seed t-1");
        upsert(&db, &sample_task("t-2", "forge")).expect("seed t-2");
        upsert(&db, &sample_task("t-1", "other")).expect("seed the other project's t-1");

        assert!(delete(&db, "forge", &TaskId::from("t-1")).expect("delete"));
        assert!(
            !delete(&db, "forge", &TaskId::from("t-1")).expect("delete again"),
            "a row that is not there deletes to false",
        );
        let read = list(&db).expect("list");
        assert_eq!(read.len(), 2, "one row left per project: {read:?}");
        assert!(
            read.iter().any(|t| t.project_name == "forge" && t.id == TaskId::from("t-2")),
            "the deleted row is gone from the store, not just from memory: {read:?}",
        );
        assert!(
            read.iter().any(|t| t.project_name == "other" && t.id == TaskId::from("t-1")),
            "and a same-named row under another project is its own row: {read:?}",
        );
    }

    #[test]
    fn an_absent_table_reads_as_empty_not_an_error() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        assert!(list(&db).expect("list").is_empty(), "a fresh database has no tasks");
    }

    /// Write a raw JSON row, the way an older forge wrote it.
    fn write_raw(db: &Db, key: &str, json: &str) {
        let txn = db.database().begin_write().expect("write txn");
        {
            let mut table = txn.open_table(TASKS).expect("open");
            table.insert(key, json.as_bytes()).expect("insert");
        }
        txn.commit().expect("commit");
    }

    /// A row an earlier forge wrote: `artifact` as a bare string, the
    /// estimate as free words.
    #[test]
    fn a_legacy_artifact_row_reads_as_a_link() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        write_raw(
            &db,
            "forge\u{0}t-1",
            r#"{
                "id": "t-1", "project_name": "forge", "subject": "old row",
                "active_form": null, "detail": null, "status": "in_progress",
                "owner": null, "parent": null,
                "artifact": "https://github.com/busytools/forge/pull/1889",
                "estimate": "1d",
                "created_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                "updated_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0}
            }"#,
        );
        let read = list(&db).expect("list");
        assert_eq!(read.len(), 1, "the legacy row loads: {read:?}");
        let task = &read[0];
        assert_eq!(task.links.len(), 1, "the artifact folded into a link");
        assert_eq!(task.links[0].kind, LinkKind::Pr, "classified by its shape");
        assert_eq!(task.links[0].target, "https://github.com/busytools/forge/pull/1889",);
        assert_eq!(
            task.estimate.as_ref().map(|e| (e.words.as_str(), e.secs)),
            Some(("1d", 86_400)),
            "the legacy estimate parsed with its words kept",
        );
    }

    /// The old `blocked` spelling is a wait whose reason was never stated:
    /// the board draws it as a miss rather than a blank.
    #[test]
    fn a_legacy_blocked_row_reads_as_an_unstated_wait() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        write_raw(
            &db,
            "forge\u{0}t-2",
            r#"{
                "id": "t-2", "project_name": "forge", "subject": "stuck row",
                "active_form": null, "detail": null, "status": "blocked",
                "owner": null, "parent": null,
                "created_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                "updated_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0}
            }"#,
        );
        let read = list(&db).expect("list");
        assert_eq!(read.len(), 1, "the blocked row loads: {read:?}");
        assert_eq!(read[0].status, TaskStatus::Waiting);
        assert_eq!(
            read[0].waiting_on,
            Some(Waiting {
                kind: None,
                detail: None,
                question: None,
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                since: None,
                raised_at: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            "no kind, no words - the miss the board shows",
        );
    }

    /// The wait the old board stored as `decision` is today's wait on the
    /// user: an upgrade must load the row as the wait it was, never skip it
    /// and hide a parked row from the board.
    #[test]
    fn a_legacy_decision_wait_reads_as_a_wait_on_the_user() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        write_raw(
            &db,
            "forge\u{0}t-4",
            r#"{
                "id": "t-4", "project_name": "forge", "subject": "old park",
                "active_form": null, "detail": null, "status": "waiting",
                "owner": null, "parent": null,
                "waiting_on": {"kind": "decision", "detail": "ship it?", "on": null, "verification": false},
                "created_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                "updated_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0}
            }"#,
        );
        let read = list(&db).expect("list");
        assert_eq!(read.len(), 1, "the decision row loads rather than vanishing: {read:?}");
        assert_eq!(
            read[0].waiting_on.as_ref().and_then(|wait| wait.kind),
            Some(forge_primitives::tasks::WaitingKind::User),
            "the old `decision` spelling is the wait on the user",
        );
    }

    /// Every field of a stored `Waiting` round-trips through the record
    /// seam: a field missing from `RecordWaiting` would be silently dropped
    /// on load, so a populated wait must read back equal to what was written.
    #[test]
    fn every_wait_field_round_trips_through_the_store() {
        use forge_primitives::tasks::{
            Deadline, DefaultIfIgnored, Snooze, SnoozeUntil, WaitingKind,
        };
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700);
        let mut task = sample_task("t-full", "forge");
        task.status = TaskStatus::Waiting;
        task.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: Some("waiting on the two blockers".to_owned()),
            question: Some("is this the shape?".to_owned()),
            on: vec![TaskId::from("b-1"), TaskId::from("b-2")],
            verification: true,
            parked: true,
            replan: true,
            since: Some(at + std::time::Duration::from_secs(10)),
            raised_at: Some(at + std::time::Duration::from_secs(70)),
            due: Some(Deadline {
                at: at + std::time::Duration::from_secs(20),
                default: DefaultIfIgnored::Escalate,
                ran_at: Some(at + std::time::Duration::from_secs(30)),
                period_secs: Some(1_800),
            }),
            acknowledged_at: Some(at + std::time::Duration::from_secs(40)),
            snoozed: Some(Snooze {
                until: SnoozeUntil::At(at + std::time::Duration::from_secs(50)),
                since: at + std::time::Duration::from_secs(45),
            }),
            expired_at: Some(at + std::time::Duration::from_secs(60)),
        });
        upsert(&db, &task).expect("write");
        let read = list(&db).expect("list");
        assert_eq!(read, vec![task], "every Waiting field survives the record seam");
        assert_eq!(
            read[0].waiting_on.as_ref().and_then(|wait| wait.raised_at),
            Some(at + std::time::Duration::from_secs(70)),
            "the raise stamp survives the record seam",
        );
    }

    /// A fresh row round-trips through the record shape unchanged.
    #[test]
    fn a_current_row_round_trips_through_the_store() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        let mut task = sample_task("t-3", "forge");
        task.estimate = Some(Estimate { words: "2h".to_owned(), secs: 7_200 });
        task.links.push(TaskLink {
            kind: LinkKind::Issue,
            label: Some("#1886".to_owned()),
            target: "https://example.invalid/issues/1886".to_owned(),
            state: Some("open".to_owned()),
            last_check: None,
            added_at: std::time::SystemTime::UNIX_EPOCH,
        });
        upsert(&db, &task).expect("write");
        assert_eq!(list(&db).expect("list"), vec![task], "no migration touches a current row");
    }

    /// A dependency wait stored before blocker sets: the old single id, a
    /// null, and an absent key all decode; a two-blocker set round-trips
    /// sorted, and an unsorted duplicated array decodes sorted and deduped.
    #[test]
    fn legacy_wait_records_decode_their_single_blocker_into_a_set() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        write_raw(
            &db,
            "forge\u{0}t-1",
            r#"{
                "id": "t-1", "project_name": "forge", "subject": "legacy one",
                "status": "waiting",
                "waiting_on": {"kind": "dependency", "on": "t-9"},
                "created_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                "updated_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0}
            }"#,
        );
        write_raw(
            &db,
            "forge\u{0}t-2",
            r#"{
                "id": "t-2", "project_name": "forge", "subject": "legacy null",
                "status": "waiting",
                "waiting_on": {"kind": "dependency", "on": null},
                "created_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                "updated_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0}
            }"#,
        );
        write_raw(
            &db,
            "forge\u{0}t-3",
            r#"{
                "id": "t-3", "project_name": "forge", "subject": "legacy absent",
                "status": "waiting",
                "waiting_on": {"kind": "dependency"},
                "created_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                "updated_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0}
            }"#,
        );
        write_raw(
            &db,
            "forge\u{0}t-5",
            r#"{
                "id": "t-5", "project_name": "forge", "subject": "legacy unsorted",
                "status": "waiting",
                "waiting_on": {"kind": "dependency", "on": ["b", "a", "a"]},
                "created_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                "updated_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0}
            }"#,
        );
        let read = list(&db).expect("list");
        assert_eq!(read.len(), 4, "all four legacy records decode: {read:?}");
        let on_of = |id: &str| {
            read.iter()
                .find(|task| task.id == TaskId::from(id))
                .and_then(|task| task.waiting_on.as_ref())
                .map(|wait| wait.on.clone())
                .expect("the row holds its wait")
        };
        assert_eq!(
            on_of("t-1"),
            vec![TaskId::from("t-9")],
            "a single id becomes a one-element set",
        );
        assert!(on_of("t-2").is_empty(), "a null decodes as an empty set");
        assert!(on_of("t-3").is_empty(), "an absent key decodes as an empty set");
        assert_eq!(
            on_of("t-5"),
            vec![TaskId::from("a"), TaskId::from("b")],
            "an unsorted duplicated array decodes sorted and deduped",
        );

        let mut two = sample_task("t-4", "forge");
        two.waiting_on = Some(Waiting {
            kind: Some(forge_primitives::tasks::WaitingKind::Dependency),
            detail: None,
            question: None,
            on: vec![TaskId::from("t-1"), TaskId::from("t-2")],
            verification: false,
            parked: false,
            replan: false,
            since: None,
            raised_at: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
        });
        upsert(&db, &two).expect("write");
        let read = list(&db).expect("list");
        let stored =
            read.iter().find(|task| task.id == TaskId::from("t-4")).expect("the two-blocker row");
        assert_eq!(
            stored.waiting_on.as_ref().map(|wait| wait.on.clone()),
            Some(vec![TaskId::from("t-1"), TaskId::from("t-2")]),
            "a two-blocker record round-trips sorted",
        );
    }
}
