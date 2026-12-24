//! Durable task history: one append-only row per status transition.
//!
//! Read by the board's worked-time computation and the retro's metrics;
//! never rewritten. Keys carry project, task and the instant, so a read
//! comes back grouped by task and ordered by time within each.

use anyhow::Context;
use forge_primitives::tasks::{TaskId, TaskTransition};
use redb::{ReadableTable, TableDefinition};

use super::Db;

const TASK_HISTORY: TableDefinition<&str, &[u8]> = TableDefinition::new("task_history");

/// The row key for one transition: project, task, and the instant as
/// zero-padded nanos, so a task's rows read in the order they happened.
fn row_key(transition: &TaskTransition) -> String {
    let nanos =
        transition.at.duration_since(std::time::SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{}\u{0}{}\u{0}{nanos:040}", transition.project_name, transition.task_id.as_str())
}

/// Append `transitions`; never rewrites what is there.
pub fn append(db: &Db, transitions: &[TaskTransition]) -> anyhow::Result<()> {
    let txn = db.database().begin_write()?;
    append_in(&txn, transitions)?;
    txn.commit()?;
    Ok(())
}

/// Append `transitions` in a caller-opened transaction, so a status
/// transition can ride a larger atomic write (a chase's park lands with
/// the ask that names it).
pub(crate) fn append_in(
    txn: &redb::WriteTransaction,
    transitions: &[TaskTransition],
) -> anyhow::Result<()> {
    let mut table = txn.open_table(TASK_HISTORY)?;
    for transition in transitions {
        let value = serde_json::to_vec(transition).context("serialize transition")?;
        table.insert(row_key(transition).as_str(), value.as_slice())?;
    }
    Ok(())
}

/// One task's transitions, in time order - the targeted read a writer
/// needs when it already knows its row and could not afford the whole
/// project's log (the chase's escalation gate, once per escalation).
pub fn list_for_task(db: &Db, project: &str, task: &TaskId) -> anyhow::Result<Vec<TaskTransition>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(TASK_HISTORY) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    // The key is `project\0task\0nanos`, so one prefix selects exactly the
    // task's own rows: a sibling with a longer id (`t-1` vs `t-10`) sorts
    // after the terminator, never inside it.
    let prefix = format!("{project}\u{0}{}\u{0}", task.as_str());
    let mut out = Vec::new();
    for entry in table.range(prefix.as_str()..)? {
        let (key, value) = entry?;
        if !key.value().starts_with(&prefix) {
            break;
        }
        match serde_json::from_slice::<TaskTransition>(value.value()) {
            Ok(transition) => out.push(transition),
            Err(err) => tracing::warn!(
                target: "forge_store::task_history",
                row = %key.value(),
                error = %err,
                "skipping history row that failed to decode",
            ),
        }
    }
    Ok(out)
}

/// `project`'s transitions, grouped by task and ordered by time.
pub fn list_for_project(db: &Db, project: &str) -> anyhow::Result<Vec<TaskTransition>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(TASK_HISTORY) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let prefix = format!("{project}\u{0}");
    let mut out = Vec::new();
    for entry in table.iter()? {
        // The whole table is walked and filtered, which is the cost a
        // targeted read exists to avoid; the test-only counter observes it.
        #[cfg(any(test, feature = "testing"))]
        db.project_history_rows.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (key, value) = entry?;
        if !key.value().starts_with(&prefix) {
            continue;
        }
        match serde_json::from_slice::<TaskTransition>(value.value()) {
            Ok(transition) => out.push(transition),
            Err(err) => tracing::warn!(
                target: "forge_store::task_history",
                row = %key.value(),
                error = %err,
                "skipping history row that failed to decode",
            ),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use forge_primitives::tasks::{By, TaskId, TaskStatus};
    use tempfile::tempdir;

    fn open_db(dir: &Path) -> Db {
        Db::open(&dir.join("db.redb")).expect("open db")
    }

    fn transition(task: &str, project: &str, at_secs: u64, to: TaskStatus) -> TaskTransition {
        TaskTransition {
            task_id: TaskId::from(task),
            project_name: project.to_owned(),
            from: Some(TaskStatus::Pending),
            to,
            at: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at_secs),
            by: By::System,
        }
    }

    #[test]
    fn history_appends_and_reads_back_for_its_project() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        append(
            &db,
            &[
                transition("t-1", "forge", 20, TaskStatus::Completed),
                transition("t-1", "forge", 10, TaskStatus::InProgress),
                transition("t-2", "other", 30, TaskStatus::InProgress),
            ],
        )
        .expect("append");
        let forge = list_for_project(&db, "forge").expect("list");
        assert_eq!(forge.len(), 2, "only forge's transitions: {forge:?}");
        assert!(forge[0].at < forge[1].at, "oldest first within the task");
        assert_eq!(forge[0].to, TaskStatus::InProgress);
        assert_eq!(forge[1].to, TaskStatus::Completed);
    }

    #[test]
    fn an_absent_history_table_reads_as_empty() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        assert!(list_for_project(&db, "forge").expect("list").is_empty());
    }

    /// One task's read is scoped to its own key: a sibling task sharing a
    /// prefix, another project's row of the same id, and the neighbours on
    /// either side stay out of it.
    #[test]
    fn a_task_read_carries_only_its_own_transitions() {
        let dir = tempdir().expect("tempdir");
        let db = open_db(dir.path());
        append(
            &db,
            &[
                transition("t-1", "forge", 10, TaskStatus::InProgress),
                transition("t-1", "forge", 20, TaskStatus::Waiting),
                transition("t-10", "forge", 15, TaskStatus::InProgress),
                transition("t-1", "other", 30, TaskStatus::InProgress),
            ],
        )
        .expect("append");

        let mine = list_for_task(&db, "forge", &TaskId::from("t-1")).expect("list");
        assert_eq!(mine.len(), 2, "only forge's t-1: {mine:?}");
        assert_eq!(
            mine[0].at,
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10)
        );
        assert_eq!(
            mine[1].at,
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(20)
        );
        assert!(
            mine.iter()
                .all(|step| step.task_id == TaskId::from("t-1") && step.project_name == "forge")
        );
        assert!(
            list_for_task(&db, "forge", &TaskId::from("t-missing")).expect("list").is_empty(),
            "a row with no history reads as empty",
        );
    }
}
