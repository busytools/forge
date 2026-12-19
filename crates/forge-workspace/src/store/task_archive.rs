//! Durable archive: task rows whose tree has closed.
//!
//! Append-only, and never read by the live board - the retro and any
//! history view read here. Rows leave only when their project is deleted.

use anyhow::Context;
use forge_primitives::tasks::Task;
use redb::{ReadableTable, TableDefinition};

use super::Db;

const TASK_ARCHIVE: TableDefinition<&str, &[u8]> = TableDefinition::new("tasks_archive");

/// The row key for `task`: its project as well as its id.
fn row_key(task: &Task) -> String {
    format!("{}\u{0}{}", task.project_name, task.id.as_str())
}

/// Append `tasks`; never rewrites what is there.
pub fn append(db: &Db, tasks: &[Task]) -> anyhow::Result<()> {
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(TASK_ARCHIVE)?;
        for task in tasks {
            let value = serde_json::to_vec(task).context("serialize archived task")?;
            table.insert(row_key(task).as_str(), value.as_slice())?;
        }
    }
    txn.commit()?;
    Ok(())
}

/// Take `tasks` back off the archive. A row that is not there is not an
/// error: the caller read the set it is removing, and a concurrent restore
/// that already took it leaves nothing to do.
pub fn remove(db: &Db, tasks: &[Task]) -> anyhow::Result<()> {
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(TASK_ARCHIVE)?;
        for task in tasks {
            table.remove(row_key(task).as_str())?;
        }
    }
    txn.commit()?;
    Ok(())
}

/// `project`'s archived rows.
pub fn list_for_project(db: &Db, project: &str) -> anyhow::Result<Vec<Task>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(TASK_ARCHIVE) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let prefix = format!("{project}\u{0}");
    let mut out = Vec::new();
    for entry in table.iter()? {
        let (key, value) = entry?;
        if !key.value().starts_with(&prefix) {
            continue;
        }
        match super::tasks::decode_record(value.value()) {
            Ok(task) => out.push(task),
            Err(err) => tracing::warn!(
                target: "forge_workspace::store::task_archive",
                row = %key.value(),
                error = %err,
                "skipping archived row that failed to decode",
            ),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use forge_primitives::tasks::{Task, TaskId, TaskStatus};
    use tempfile::tempdir;

    fn open_db(dir: &Path) -> Db {
        Db::open(&dir.join("db.redb")).expect("open db")
    }

    fn archived_task(id: &str, project: &str) -> Task {
        Task {
            id: TaskId::from(id),
            project_name: project.to_owned(),
            subject: format!("subject {id}"),
            active_form: None,
            detail: None,
            status: TaskStatus::Completed,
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
            archived_at: Some(std::time::SystemTime::UNIX_EPOCH),
            created_at: std::time::SystemTime::UNIX_EPOCH,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn archived_rows_append_and_read_back_for_their_project() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        append(&db, &[archived_task("t-1", "forge"), archived_task("t-2", "other")])
            .expect("append");
        let forge = list_for_project(&db, "forge").expect("list");
        assert_eq!(forge.len(), 1, "only forge's archived rows: {forge:?}");
        assert_eq!(forge[0].id, TaskId::from("t-1"));
        assert!(forge[0].archived_at.is_some(), "an archived row carries its stamp");
    }

    #[test]
    fn an_absent_archive_table_reads_as_empty() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        assert!(list_for_project(&db, "forge").expect("list").is_empty());
    }

    /// A row archived before blocker sets carried a single id; it still
    /// loads through the record seam rather than being skipped.
    #[test]
    fn a_legacy_archived_row_with_a_single_blocker_loads() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        {
            let txn = db.database().begin_write().expect("write");
            {
                let mut table = txn.open_table(TASK_ARCHIVE).expect("table");
                table
                    .insert(
                        "forge\u{0}t-9",
                        r#"{
                            "id": "t-9", "project_name": "forge", "subject": "old waiter",
                            "status": "waiting",
                            "waiting_on": {"kind": "dependency", "on": "t-1", "verification": false},
                            "archived_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                            "created_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                            "updated_at": {"secs_since_epoch": 0, "nanos_since_epoch": 0}
                        }"#
                            .as_bytes(),
                    )
                    .expect("insert");
            }
            txn.commit().expect("commit");
        }
        let read = list_for_project(&db, "forge").expect("list");
        assert_eq!(
            read.len(),
            1,
            "the legacy archived row loads rather than being skipped: {read:?}",
        );
        assert_eq!(
            read[0].waiting_on.as_ref().map(|wait| wait.on.clone()),
            Some(vec![TaskId::from("t-1")]),
            "the single legacy blocker reads as a one-element set",
        );
    }
}
