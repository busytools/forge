//! The one-time migration of the durable store from the pre-cut seat
//! vocabulary.
//!
//! The project seat's reserved label becomes `orchestrator`. Before this
//! cut a thread could legally be labelled `orchestrator`, so every stored
//! row already carrying that label is first moved to
//! `orchestrator-legacy-<n>` - one counter across the `sessions` and
//! `dynamic_workers` tables, each in key order, with a session row and a
//! dynamic row for the same seat paired and numbered together. After that
//! the rewrite re-keys the project seat's own row and rewrites every
//! stored seat reference under the vocabulary map.
//!
//! The whole rewrite is one write transaction, and the `migration_versions`
//! row is written inside it only after the postcondition passes, so a boot
//! either lands the migration whole or changes nothing. The cron, Gotify
//! and Slack rows are deliberately untouched: the rollout recreates them
//! from each seat's captured lists, and a stale row is removed by its
//! seat's respawn.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, anyhow};
use redb::{ReadableTable, TableDefinition};
use serde_json::Value;

use super::sessions::ProjectIdentity;
use super::{Db, sessions};

const SESSIONS: TableDefinition<(&str, &str, &str), &[u8]> = TableDefinition::new("sessions");
const DYNAMIC_WORKERS: TableDefinition<(&str, &str), &[u8]> =
    TableDefinition::new("dynamic_workers");
const HANDOFFS: TableDefinition<&str, &[u8]> = TableDefinition::new("handoffs");
const TASKS: TableDefinition<&str, &[u8]> = TableDefinition::new("tasks");
const TASK_ARCHIVE: TableDefinition<&str, &[u8]> = TableDefinition::new("tasks_archive");
const TASK_HISTORY: TableDefinition<&str, &[u8]> = TableDefinition::new("task_history");
const REVIEW_THREADS: TableDefinition<(&str, &str), &[u8]> = TableDefinition::new("review_threads");
const REVIEWS: TableDefinition<(&str, &str), &[u8]> = TableDefinition::new("reviews");
const MIGRATION_VERSIONS: TableDefinition<&str, &str> = TableDefinition::new("migration_versions");

/// The literal key this migration stamps into `migration_versions`.
pub const RESERVED_LABEL_MIGRATION: &str = "reserved_label_v1";

/// The pre-cut label a project seat's stored row carried.
const OLD_SEAT_LABEL: &str = "lead";

/// The prefix a colliding thread label is moved under.
const LEGACY_PREFIX: &str = "orchestrator-legacy-";

/// One row renamed away from the label the re-keyed project seat now
/// claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatRename {
    /// The table the row is in: `sessions` or `dynamic_workers`.
    pub table: &'static str,
    /// The project the row belongs to, when its identity resolves.
    pub project: Option<String>,
    pub old_label: String,
    pub new_label: String,
}

/// What the migration did, for the boot's report.
#[derive(Debug, Default)]
pub struct ReservedLabelOutcome {
    /// The version row was already there: nothing ran.
    pub already_applied: bool,
    /// Session rows whose key or stored text the rewrite changed.
    pub sessions_rewritten: usize,
    /// Dynamic rows whose key or stored text the rewrite changed.
    pub dynamic_rewritten: usize,
    /// Task, archive, history, handoff and review rows the rewrite
    /// changed.
    pub other_rows_rewritten: usize,
    /// The `orchestrator`-labelled thread rows moved to a legacy label.
    pub renamed: Vec<SeatRename>,
    /// Rows that would not decode. They are logged, left as they are, and
    /// exempt from the postcondition.
    pub skipped: usize,
}

/// The applied-at stamp for this migration, when it has run.
pub fn applied_at(db: &Db) -> anyhow::Result<Option<String>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(MIGRATION_VERSIONS) {
        Ok(table) => table,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Some(value) = table.get(RESERVED_LABEL_MIGRATION)? else {
        return Ok(None);
    };
    Ok(Some(value.value().to_owned()))
}

/// Rewrite the durable store for the reserved label, once.
///
/// A collision it cannot resolve, a failed write, or a postcondition the
/// rewritten rows cannot meet is an error: the caller aborts the boot and
/// names the backup path, because a half-understood store must not start
/// a session under an ambiguous seat.
pub fn migrate_reserved_label(
    db: &Db,
    projects: &[ProjectIdentity],
) -> anyhow::Result<ReservedLabelOutcome> {
    if applied_at(db)?.is_some() {
        return Ok(ReservedLabelOutcome {
            already_applied: true,
            ..ReservedLabelOutcome::default()
        });
    }
    let snapshot = read_snapshot(db)?;
    let plan = build_plan(&snapshot, projects)?;
    let outcome = apply(db, &plan)?;
    Ok(outcome)
}

/// Every table the rewrite may touch, read once.
struct Snapshot {
    sessions: Vec<((String, String, String), Vec<u8>)>,
    dynamic: Vec<((String, String), Vec<u8>)>,
    handoffs: Vec<(String, Vec<u8>)>,
    tasks: Vec<(String, Vec<u8>)>,
    task_archive: Vec<(String, Vec<u8>)>,
    task_history: Vec<(String, Vec<u8>)>,
    review_threads: Vec<((String, String), Vec<u8>)>,
    reviews: Vec<((String, String), Vec<u8>)>,
    /// Tables that exist under a type this build does not read. They are
    /// skipped (warned, exempt from the postcondition) rather than
    /// aborting: the boot's own load of such a table already fails
    /// non-fatally, and the seat rows are what this migration must get
    /// right.
    unreadable: BTreeSet<&'static str>,
}

fn read_snapshot(db: &Db) -> anyhow::Result<Snapshot> {
    let txn = db.database().begin_read()?;
    let mut unreadable = BTreeSet::new();
    let mut sessions = Vec::new();
    match txn.open_table(SESSIONS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                let (org, project, label) = key.value();
                sessions.push((
                    (org.to_owned(), project.to_owned(), label.to_owned()),
                    value.value().to_vec(),
                ));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => return Err(error.into()),
    }
    let mut dynamic = Vec::new();
    match txn.open_table(DYNAMIC_WORKERS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                let (project_key, label) = key.value();
                dynamic.push(((project_key.to_owned(), label.to_owned()), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => return Err(error.into()),
    }
    let mut handoffs = Vec::new();
    match txn.open_table(HANDOFFS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                handoffs.push((key.value().to_owned(), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("handoffs", &error);
            unreadable.insert("handoffs");
        }
    }
    let mut tasks = Vec::new();
    match txn.open_table(TASKS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                tasks.push((key.value().to_owned(), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("tasks", &error);
            unreadable.insert("tasks");
        }
    }
    let mut task_archive = Vec::new();
    match txn.open_table(TASK_ARCHIVE) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                task_archive.push((key.value().to_owned(), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("tasks_archive", &error);
            unreadable.insert("tasks_archive");
        }
    }
    let mut task_history = Vec::new();
    match txn.open_table(TASK_HISTORY) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                task_history.push((key.value().to_owned(), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("task_history", &error);
            unreadable.insert("task_history");
        }
    }
    let mut review_threads = Vec::new();
    match txn.open_table(REVIEW_THREADS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                let (project, branch) = key.value();
                review_threads
                    .push(((project.to_owned(), branch.to_owned()), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("review_threads", &error);
            unreadable.insert("review_threads");
        }
    }
    let mut reviews = Vec::new();
    match txn.open_table(REVIEWS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                let (project, branch) = key.value();
                reviews.push(((project.to_owned(), branch.to_owned()), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("reviews", &error);
            unreadable.insert("reviews");
        }
    }
    Ok(Snapshot {
        sessions,
        dynamic,
        handoffs,
        tasks,
        task_archive,
        task_history,
        review_threads,
        reviews,
        unreadable,
    })
}

fn warn_unreadable(table: &'static str, error: &redb::TableError) {
    tracing::warn!(
        target: "forge_workspace::store::reserved_label",
        table,
        %error,
        "skipping a table this build cannot read; its rows are left as they are",
    );
}

/// One row the plan will rewrite: its old key, its new key, and the bytes
/// to store under it. `None` bytes mean the row is skipped (undecodable).
struct Change<K> {
    old_key: K,
    new_key: K,
    value: Vec<u8>,
    changed: bool,
}

/// Everything the rewrite will do, decided before the write transaction
/// opens.
struct Plan {
    sessions: Vec<Change<(String, String, String)>>,
    dynamic: Vec<Change<(String, String)>>,
    handoffs: Vec<Change<String>>,
    tasks: Vec<Change<String>>,
    task_archive: Vec<Change<String>>,
    task_history: Vec<Change<String>>,
    review_threads: Vec<Change<(String, String)>>,
    reviews: Vec<Change<(String, String)>>,
    /// The old `orchestrator` thread label in a project, moved to its
    /// legacy name. Keyed by `(org, project)` for session-scoped rows and
    /// by project name for rows that carry no org.
    legacy_by_project: BTreeMap<(String, String), String>,
    legacy_by_name: BTreeMap<String, Option<String>>,
    /// Projects that stored a project-seat row before the rewrite.
    seat_projects: BTreeSet<(String, String)>,
    renamed: Vec<SeatRename>,
    skipped: usize,
    /// Tables this build cannot read, exempt from the postcondition.
    unreadable: BTreeSet<&'static str>,
}

fn build_plan(snapshot: &Snapshot, projects: &[ProjectIdentity]) -> anyhow::Result<Plan> {
    let mut legacy_by_project: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut renamed: Vec<SeatRename> = Vec::new();
    let mut counter = 0usize;

    // The pre-scan, in stable order: session rows first (key order), then
    // dynamic rows (key order). A session row and a dynamic row for the
    // same seat share a number; any other candidate takes the next one.
    for ((org, project, label), _) in &snapshot.sessions {
        if label != sessions::ORCHESTRATOR_LABEL {
            continue;
        }
        counter += 1;
        let new_label = format!("{LEGACY_PREFIX}{counter}");
        legacy_by_project.insert((org.clone(), project.clone()), new_label.clone());
        renamed.push(SeatRename {
            table: "sessions",
            project: Some(format!("{org}/{project}")),
            old_label: label.clone(),
            new_label,
        });
    }
    let identity_for_key = |key: &str| projects.iter().find(|project| project.key == key);
    for ((project_key, label), _) in &snapshot.dynamic {
        if label != sessions::ORCHESTRATOR_LABEL {
            continue;
        }
        if let Some(identity) = identity_for_key(project_key)
            && let Some(new_label) =
                legacy_by_project.get(&(identity.org.clone(), identity.name.clone())).cloned()
        {
            renamed.push(SeatRename {
                table: "dynamic_workers",
                project: Some(format!("{}/{}", identity.org, identity.name)),
                old_label: label.clone(),
                new_label,
            });
            continue;
        }
        counter += 1;
        let new_label = format!("{LEGACY_PREFIX}{counter}");
        renamed.push(SeatRename {
            table: "dynamic_workers",
            project: Some(project_key.clone()),
            old_label: label.clone(),
            new_label,
        });
    }

    let mut legacy_by_name: BTreeMap<String, Option<String>> = BTreeMap::new();
    for ((org, project, _), _) in &snapshot.sessions {
        let Some(new_label) = legacy_by_project.get(&(org.clone(), project.clone())) else {
            continue;
        };
        match legacy_by_name.entry(project.clone()).or_insert_with(|| Some(new_label.clone())) {
            Some(existing) if existing == new_label => {}
            _ => {
                legacy_by_name.insert(project.clone(), None);
            }
        }
    }

    let mut plan = Plan {
        sessions: Vec::new(),
        dynamic: Vec::new(),
        handoffs: Vec::new(),
        tasks: Vec::new(),
        task_archive: Vec::new(),
        task_history: Vec::new(),
        review_threads: Vec::new(),
        reviews: Vec::new(),
        legacy_by_project,
        legacy_by_name,
        seat_projects: BTreeSet::new(),
        renamed,
        skipped: 0,
        unreadable: snapshot.unreadable.clone(),
    };

    for ((org, project, label), bytes) in &snapshot.sessions {
        let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else {
            tracing::warn!(
                target: "forge_workspace::store::reserved_label",
                table = "sessions",
                key = %format!("{org}/{project}/{label}"),
                "skipping a session row that failed to decode",
            );
            plan.skipped += 1;
            continue;
        };
        // A skipped seat row is exempt from the postcondition, so the
        // project is only required to hold a seat row when its own row
        // decoded and could be re-keyed.
        if label == OLD_SEAT_LABEL {
            plan.seat_projects.insert((org.clone(), project.clone()));
        }
        let new_label = if label == OLD_SEAT_LABEL {
            sessions::ORCHESTRATOR_LABEL.to_owned()
        } else if label == sessions::ORCHESTRATOR_LABEL {
            plan.legacy_by_project
                .get(&(org.clone(), project.clone()))
                .cloned()
                .unwrap_or_else(|| label.clone())
        } else {
            label.clone()
        };
        let mut changed = new_label != *label;
        if let Some(Value::String(stored)) = value.get("label").cloned()
            && stored != new_label
        {
            set_string(&mut value, &["label"], &new_label);
            changed = true;
        }
        changed |= rewrite_spawn_text(&mut value);
        let new_key = (org.clone(), project.clone(), new_label);
        plan.sessions.push(Change {
            old_key: (org.clone(), project.clone(), label.clone()),
            new_key,
            value: serde_json::to_vec(&value).context("encode the migrated session record")?,
            changed,
        });
    }

    for ((project_key, label), bytes) in &snapshot.dynamic {
        let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else {
            tracing::warn!(
                target: "forge_workspace::store::reserved_label",
                table = "dynamic_workers",
                key = %format!("{project_key}/{label}"),
                "skipping a dynamic worker row that failed to decode",
            );
            plan.skipped += 1;
            continue;
        };
        let new_label = if label == sessions::ORCHESTRATOR_LABEL {
            match identity_for_key(project_key) {
                Some(identity) => plan
                    .legacy_by_project
                    .get(&(identity.org.clone(), identity.name.clone()))
                    .cloned()
                    .unwrap_or_else(|| label.clone()),
                None => plan
                    .renamed
                    .iter()
                    .find(|rename| {
                        rename.table == "dynamic_workers"
                            && rename.old_label == *label
                            && rename.project.as_deref() == Some(project_key.as_str())
                    })
                    .map_or_else(|| label.clone(), |rename| rename.new_label.clone()),
            }
        } else {
            label.clone()
        };
        let mut changed = new_label != *label;
        if let Some(Value::String(stored)) = value.get("label").cloned()
            && stored != new_label
        {
            set_string(&mut value, &["label"], &new_label);
        }
        changed |= rewrite_spawn_text(&mut value);
        plan.dynamic.push(Change {
            old_key: (project_key.clone(), label.clone()),
            new_key: (project_key.clone(), new_label),
            value: serde_json::to_vec(&value).context("encode the migrated dynamic row")?,
            changed,
        });
    }

    for (key, bytes) in &snapshot.tasks {
        match rewrite_task_row(key, bytes, &plan) {
            Ok(Some(change)) => plan.tasks.push(change),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "tasks",
                    key = %key,
                    %error,
                    "skipping a task row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, bytes) in &snapshot.task_archive {
        match rewrite_task_row(key, bytes, &plan) {
            Ok(Some(change)) => plan.task_archive.push(change),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "tasks_archive",
                    key = %key,
                    %error,
                    "skipping an archived task row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, bytes) in &snapshot.task_history {
        match rewrite_history_row(key, bytes, &plan) {
            Ok(Some(change)) => plan.task_history.push(change),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "task_history",
                    key = %key,
                    %error,
                    "skipping a history row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, bytes) in &snapshot.handoffs {
        match rewrite_handoff_row(key, bytes, &plan) {
            Ok(Some(change)) => plan.handoffs.push(change),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "handoffs",
                    key = %key,
                    %error,
                    "skipping a handoff row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, bytes) in &snapshot.review_threads {
        match rewrite_review_row(key, bytes, &plan) {
            Ok(Some(change)) => plan.review_threads.push(change),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "review_threads",
                    key = %format!("{}/{}", key.0, key.1),
                    %error,
                    "skipping a review thread row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, bytes) in &snapshot.reviews {
        match rewrite_review_row(key, bytes, &plan) {
            Ok(Some(change)) => plan.reviews.push(change),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "reviews",
                    key = %format!("{}/{}", key.0, key.1),
                    %error,
                    "skipping a reviews row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }

    check_collisions(&plan)?;
    Ok(plan)
}

/// A collision is a label that, after the renames, two rows would share.
/// It is reported rather than resolved: picking one of two seats is the
/// user's call, and a guess would attach one thread's history to another.
fn check_collisions(plan: &Plan) -> anyhow::Result<()> {
    let mut seen: BTreeMap<(String, String, String), (String, String, String)> = BTreeMap::new();
    for change in &plan.sessions {
        let old_key =
            (change.old_key.0.clone(), change.old_key.1.clone(), change.old_key.2.clone());
        if let Some(previous) = seen.insert(change.new_key.clone(), old_key.clone())
            && previous != old_key
        {
            return Err(anyhow!(
                "orchestrator label collision: {} (rows: sessions:{}/{}/{}, sessions:{}/{}/{})",
                change.new_key.2,
                previous.0,
                previous.1,
                previous.2,
                change.old_key.0,
                change.old_key.1,
                change.old_key.2,
            ));
        }
    }
    let mut seen_dynamic: BTreeMap<(String, String), (String, String)> = BTreeMap::new();
    for change in &plan.dynamic {
        if let Some(previous) = seen_dynamic.insert(change.new_key.clone(), change.old_key.clone())
            && previous != change.old_key
        {
            return Err(anyhow!(
                "orchestrator label collision: {} (rows: dynamic_workers:{}/{}, dynamic_workers:{}/{})",
                change.new_key.1,
                previous.0,
                previous.1,
                change.old_key.0,
                change.old_key.1,
            ));
        }
    }
    Ok(())
}

fn apply(db: &Db, plan: &Plan) -> anyhow::Result<ReservedLabelOutcome> {
    let timestamp = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .context("format the migration's applied_at")?;
    let txn = db.database().begin_write()?;
    {
        if !plan.sessions.is_empty() {
            let mut table = txn.open_table(SESSIONS)?;
            // **Every removal before every insert.** A re-keyed project
            // seat can take the key a renamed thread row is leaving, so
            // the write order matters: an interleaved pass would remove
            // the seat it had just written.
            for change in &plan.sessions {
                if change.changed && change.old_key != change.new_key {
                    table.remove((
                        change.old_key.0.as_str(),
                        change.old_key.1.as_str(),
                        change.old_key.2.as_str(),
                    ))?;
                }
            }
            for change in &plan.sessions {
                if !change.changed {
                    continue;
                }
                table.insert(
                    (
                        change.new_key.0.as_str(),
                        change.new_key.1.as_str(),
                        change.new_key.2.as_str(),
                    ),
                    change.value.as_slice(),
                )?;
            }
        }
        if !plan.dynamic.is_empty() {
            let mut table = txn.open_table(DYNAMIC_WORKERS)?;
            for change in &plan.dynamic {
                if change.changed && change.old_key != change.new_key {
                    table.remove((change.old_key.0.as_str(), change.old_key.1.as_str()))?;
                }
            }
            for change in &plan.dynamic {
                if !change.changed {
                    continue;
                }
                table.insert(
                    (change.new_key.0.as_str(), change.new_key.1.as_str()),
                    change.value.as_slice(),
                )?;
            }
        }
        for (definition, changes) in [
            (TASKS, &plan.tasks),
            (TASK_ARCHIVE, &plan.task_archive),
            (TASK_HISTORY, &plan.task_history),
            (HANDOFFS, &plan.handoffs),
        ] {
            if changes.is_empty() {
                continue;
            }
            let mut table = txn.open_table(definition)?;
            for change in changes {
                if change.changed && change.old_key != change.new_key {
                    table.remove(change.old_key.as_str())?;
                }
            }
            for change in changes {
                if !change.changed {
                    continue;
                }
                table.insert(change.new_key.as_str(), change.value.as_slice())?;
            }
        }
        for (definition, changes) in
            [(REVIEW_THREADS, &plan.review_threads), (REVIEWS, &plan.reviews)]
        {
            if changes.is_empty() {
                continue;
            }
            let mut table = txn.open_table(definition)?;
            for change in changes {
                if !change.changed {
                    continue;
                }
                table.insert(
                    (change.new_key.0.as_str(), change.new_key.1.as_str()),
                    change.value.as_slice(),
                )?;
            }
        }
        check_postcondition(&txn, plan)?;
        let mut versions = txn.open_table(MIGRATION_VERSIONS)?;
        versions.insert(RESERVED_LABEL_MIGRATION, timestamp.as_str())?;
    }
    txn.commit().context("commit the reserved-label migration")?;
    let mut outcome = ReservedLabelOutcome {
        already_applied: false,
        sessions_rewritten: plan.sessions.iter().filter(|change| change.changed).count(),
        dynamic_rewritten: plan.dynamic.iter().filter(|change| change.changed).count(),
        other_rows_rewritten: plan
            .handoffs
            .iter()
            .chain(&plan.tasks)
            .chain(&plan.task_archive)
            .chain(&plan.task_history)
            .filter(|change| change.changed)
            .count()
            + plan.review_threads.iter().filter(|change| change.changed).count()
            + plan.reviews.iter().filter(|change| change.changed).count(),
        renamed: plan.renamed.clone(),
        skipped: plan.skipped,
    };
    for rename in &outcome.renamed {
        tracing::info!(
            target: "forge_workspace::store::reserved_label",
            event_name = "reserved_label_renamed",
            table = rename.table,
            project = rename.project.as_deref().unwrap_or("<unknown>"),
            old = %rename.old_label,
            new = %rename.new_label,
            "renamed a thread that already used the project seat's label",
        );
    }
    let by_project = plan
        .seat_projects
        .iter()
        .map(|(org, project)| {
            let count = plan
                .sessions
                .iter()
                .filter(|change| {
                    change.new_key.0 == *org
                        && change.new_key.1 == *project
                        && change.new_key.2 == sessions::ORCHESTRATOR_LABEL
                })
                .count();
            format!("{org}/{project}: {count} session row(s) rewritten")
        })
        .collect::<Vec<_>>()
        .join("; ");
    if !by_project.is_empty() {
        tracing::info!(
            target: "forge_workspace::store::reserved_label",
            event_name = "reserved_label_migrated",
            sessions_rewritten = outcome.sessions_rewritten,
            dynamic_rewritten = outcome.dynamic_rewritten,
            other_rows_rewritten = outcome.other_rows_rewritten,
            skipped = outcome.skipped,
            projects = %by_project,
            applied_at = %timestamp,
            "the durable store now names the project seat `orchestrator`",
        );
    }
    outcome.already_applied = false;
    Ok(outcome)
}

/// The postcondition, read back inside the same transaction: no non-skipped
/// row still names the old seat, and each project that stored a seat row
/// holds exactly one of them.
fn check_postcondition(txn: &redb::WriteTransaction, plan: &Plan) -> anyhow::Result<()> {
    let mut failures: Vec<String> = Vec::new();

    {
        let table = txn.open_table(SESSIONS)?;
        let mut seats: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut old_seats: Vec<String> = Vec::new();
        for entry in table.iter()? {
            let (key, value) = entry?;
            let (org, project, label) = key.value();
            let decoded = serde_json::from_slice::<Value>(value.value());
            if let Ok(body) = &decoded {
                if label == OLD_SEAT_LABEL
                    || body.get("label").and_then(Value::as_str) == Some(OLD_SEAT_LABEL)
                {
                    old_seats.push(format!("sessions:{org}/{project}/{label}"));
                }
                if label == sessions::ORCHESTRATOR_LABEL {
                    *seats.entry((org.to_owned(), project.to_owned())).or_default() += 1;
                }
            }
        }
        failures.extend(old_seats);
        for ((org, project), count) in &seats {
            let (org, project) = (org.clone(), project.clone());
            if *count > 1 {
                failures.push(format!(
                    "sessions:{org}/{project}: {count} project-seat rows after the rewrite"
                ));
                continue;
            }
            if plan.seat_projects.contains(&(org.clone(), project.clone())) && *count != 1 {
                failures.push(format!(
                    "sessions:{org}/{project}: the project seat's row did not re-key"
                ));
            }
        }
    }

    {
        let table = txn.open_table(DYNAMIC_WORKERS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let (project_key, label) = key.value();
            if serde_json::from_slice::<Value>(value.value()).is_err() {
                continue;
            }
            if label == OLD_SEAT_LABEL || label == sessions::ORCHESTRATOR_LABEL {
                failures.push(format!("dynamic_workers:{project_key}/{label}"));
            }
        }
    }

    for (definition, name) in [(TASKS, "tasks"), (TASK_ARCHIVE, "tasks_archive")] {
        if plan.unreadable.contains(name) {
            continue;
        }
        let table = txn.open_table(definition)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            if task_names_old_seat(&body) {
                failures.push(format!("{name}:{}", key.value()));
            }
        }
    }

    if !plan.unreadable.contains("task_history") {
        let table = txn.open_table(TASK_HISTORY)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            if transition_names_old_seat(&body) {
                failures.push(format!("task_history:{}", key.value()));
            }
        }
    }

    if !plan.unreadable.contains("handoffs") {
        let table = txn.open_table(HANDOFFS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let label = key.value().split('\u{0}').nth(2).unwrap_or_default();
            let body = serde_json::from_slice::<Value>(value.value()).ok();
            let body_names = body
                .as_ref()
                .and_then(|body| body.get("record"))
                .and_then(|record| record.get("slot"))
                .and_then(|slot| slot.get("label"))
                .and_then(Value::as_str)
                == Some(OLD_SEAT_LABEL);
            if label == OLD_SEAT_LABEL || body_names {
                failures.push(format!("handoffs:{}", key.value()));
            }
        }
    }

    for (definition, name) in [(REVIEW_THREADS, "review_threads"), (REVIEWS, "reviews")] {
        if plan.unreadable.contains(name) {
            continue;
        }
        let table = txn.open_table(definition)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            if review_names_old_seat(&body) {
                let (project, branch) = key.value();
                failures.push(format!("{name}:{project}/{branch}"));
            }
        }
    }

    if failures.is_empty() {
        return Ok(());
    }
    failures.sort();
    failures.dedup();
    Err(anyhow!(
        "the reserved-label migration could not reach its postcondition: {}",
        failures.join(", ")
    ))
}

/// Rewrite the spawn-record text a stored row carries under the vocabulary
/// map. Returns whether anything changed.
fn rewrite_spawn_text(value: &mut Value) -> bool {
    let mut changed = false;
    for field in ["charter", "kick", "resume_kick"] {
        let Some(Value::String(text)) = value.get(field).cloned() else {
            continue;
        };
        let rewritten = rewrite_seat_text(&text);
        if rewritten != text {
            set_string(value, &[field], &rewritten);
            changed = true;
        }
    }
    changed
}

fn rewrite_task_row(
    key: &str,
    bytes: &[u8],
    plan: &Plan,
) -> anyhow::Result<Option<Change<String>>> {
    let key = key.to_owned();
    let mut value = serde_json::from_slice::<Value>(bytes)?;
    let mut changed = false;
    let project_name = value
        .get("project_name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| key.split('\u{0}').next().map(str::to_owned))
        .unwrap_or_default();
    if let Some(owner) = value.get_mut("owner").and_then(Value::as_object_mut) {
        let org = owner.get("org").and_then(Value::as_str).unwrap_or_default().to_owned();
        let project = owner.get("project").and_then(Value::as_str).unwrap_or_default().to_owned();
        if let Some(label) = owner.get("label").and_then(Value::as_str).map(str::to_owned)
            && let Some(new_label) =
                renamed_label(plan, &label, Some(&(org, project)), &project_name)
            && new_label != label
        {
            owner.insert("label".to_owned(), Value::String(new_label));
            changed = true;
        }
    }
    if let Some(waiting) = value.get_mut("waiting_on").and_then(Value::as_object_mut)
        && waiting.get("kind").and_then(Value::as_str) == Some(OLD_SEAT_LABEL)
    {
        waiting.insert("kind".to_owned(), Value::String(sessions::ORCHESTRATOR_LABEL.to_owned()));
        changed = true;
    }
    if let Some(evidence) = value.get_mut("evidence").and_then(Value::as_object_mut)
        && let Some(claim) = evidence.remove("lead_verified")
    {
        evidence.entry("orchestrator_verified".to_owned()).or_insert(claim);
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some(Change {
        old_key: key.clone(),
        new_key: key,
        value: serde_json::to_vec(&value)?,
        changed: true,
    }))
}

fn rewrite_history_row(
    key: &str,
    bytes: &[u8],
    plan: &Plan,
) -> anyhow::Result<Option<Change<String>>> {
    let mut value = serde_json::from_slice::<Value>(bytes)?;
    let mut changed = false;
    if let Some(seat) = value
        .get_mut("by")
        .and_then(Value::as_object_mut)
        .and_then(|by| by.get_mut("seat"))
        .and_then(Value::as_object_mut)
    {
        let org = seat.get("org").and_then(Value::as_str).unwrap_or_default().to_owned();
        let project = seat.get("project").and_then(Value::as_str).unwrap_or_default().to_owned();
        if let Some(label) = seat.get("label").and_then(Value::as_str).map(str::to_owned)
            && let Some(new_label) =
                renamed_label(plan, &label, Some(&(org, project.clone())), &project)
            && new_label != label
        {
            seat.insert("label".to_owned(), Value::String(new_label));
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some(Change {
        old_key: key.to_owned(),
        new_key: key.to_owned(),
        value: serde_json::to_vec(&value)?,
        changed: true,
    }))
}

fn rewrite_handoff_row(
    key: &str,
    bytes: &[u8],
    plan: &Plan,
) -> anyhow::Result<Option<Change<String>>> {
    let parts: Vec<&str> = key.split('\u{0}').collect();
    if parts.len() < 3 {
        return Err(anyhow!("handoff key is not org/project/label/..."));
    }
    let (org, project, label) = (parts[0], parts[1], parts[2]);
    let mut value = serde_json::from_slice::<Value>(bytes)?;
    let mut changed = false;
    let mut new_label = label.to_owned();
    if let Some(renamed) =
        renamed_label(plan, label, Some(&(org.to_owned(), project.to_owned())), project)
        && renamed != label
    {
        new_label = renamed;
        changed = true;
    }
    if let Some(slot) = value
        .get_mut("record")
        .and_then(Value::as_object_mut)
        .and_then(|record| record.get_mut("slot"))
        .and_then(Value::as_object_mut)
        && slot.get("label").and_then(Value::as_str) != Some(new_label.as_str())
    {
        slot.insert("label".to_owned(), Value::String(new_label.clone()));
        changed = true;
    }
    let new_key = if new_label == label {
        key.to_owned()
    } else {
        let mut new_parts = parts.clone();
        new_parts[2] = new_label.as_str();
        new_parts.join("\u{0}")
    };
    if !changed {
        return Ok(None);
    }
    Ok(Some(Change {
        old_key: key.to_owned(),
        new_key,
        value: serde_json::to_vec(&value)?,
        changed: true,
    }))
}

fn rewrite_review_row(
    key: &(String, String),
    bytes: &[u8],
    plan: &Plan,
) -> anyhow::Result<Option<Change<(String, String)>>> {
    let mut value = serde_json::from_slice::<Value>(bytes)?;
    if !rewrite_review_authors(&mut value, plan, &key.0) {
        return Ok(None);
    }
    Ok(Some(Change {
        old_key: key.clone(),
        new_key: key.clone(),
        value: serde_json::to_vec(&value)?,
        changed: true,
    }))
}

fn rewrite_review_authors(value: &mut Value, plan: &Plan, project: &str) -> bool {
    match value {
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= rewrite_review_authors(item, plan, project);
            }
            changed
        }
        Value::Object(map) => {
            let mut changed = false;
            if let Some(author) = map.get_mut("author")
                && let Some(agent) = author.get_mut("Agent").and_then(Value::as_object_mut)
                && let Some(label) = agent.get("label").and_then(Value::as_str).map(str::to_owned)
                && let Some(new_label) = renamed_label(plan, &label, None, project)
                && new_label != label
            {
                agent.insert("label".to_owned(), Value::String(new_label));
                changed = true;
            }
            for (_, child) in map.iter_mut() {
                changed |= rewrite_review_authors(child, plan, project);
            }
            changed
        }
        _ => false,
    }
}

/// The new spelling of a stored seat label: the old project-seat label
/// becomes `orchestrator`, and a thread that already used `orchestrator`
/// becomes its legacy name for the project, when the project is known.
fn renamed_label(
    plan: &Plan,
    label: &str,
    project_key: Option<&(String, String)>,
    project_name: &str,
) -> Option<String> {
    if label == OLD_SEAT_LABEL {
        return Some(sessions::ORCHESTRATOR_LABEL.to_owned());
    }
    if label != sessions::ORCHESTRATOR_LABEL {
        return Some(label.to_owned());
    }
    if let Some(key) = project_key
        && let Some(new_label) = plan.legacy_by_project.get(key)
    {
        return Some(new_label.clone());
    }
    match plan.legacy_by_name.get(project_name) {
        Some(Some(new_label)) => Some(new_label.clone()),
        // Ambiguous across projects or no stored seat row: leave the
        // historical label as it is rather than invent a number.
        _ => Some(label.to_owned()),
    }
}

fn task_names_old_seat(value: &Value) -> bool {
    let owner = value.get("owner").and_then(|owner| owner.get("label")).and_then(Value::as_str);
    let waiting =
        value.get("waiting_on").and_then(|waiting| waiting.get("kind")).and_then(Value::as_str);
    let evidence = value.get("evidence").and_then(Value::as_object);
    owner == Some(OLD_SEAT_LABEL)
        || waiting == Some(OLD_SEAT_LABEL)
        || evidence.is_some_and(|evidence| evidence.contains_key("lead_verified"))
}

fn transition_names_old_seat(value: &Value) -> bool {
    value
        .get("by")
        .and_then(|by| by.get("seat"))
        .and_then(|seat| seat.get("label"))
        .and_then(Value::as_str)
        == Some(OLD_SEAT_LABEL)
}

fn review_names_old_seat(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(review_names_old_seat),
        Value::Object(map) => {
            let author = map
                .get("author")
                .and_then(|author| author.get("Agent"))
                .and_then(|agent| agent.get("label"))
                .and_then(Value::as_str);
            author == Some(OLD_SEAT_LABEL) || map.values().any(review_names_old_seat)
        }
        _ => false,
    }
}

fn set_string(value: &mut Value, path: &[&str], text: &str) {
    let mut cursor = value;
    for step in &path[..path.len().saturating_sub(1)] {
        let Some(next) = cursor.get_mut(*step) else {
            return;
        };
        cursor = next;
    }
    if let Some(last) = path.last()
        && let Some(map) = cursor.as_object_mut()
    {
        map.insert((*last).to_owned(), Value::String(text.to_owned()));
    }
}

/// Rewrite seat words in stored text under the vocabulary map: `lead` ->
/// `orchestrator`, `worker` -> `thread`, with their plurals and capitals.
/// Typographic and verb senses are left alone - `led`, `leading`, and
/// `lead(s) to` - because they are not seats.
fn rewrite_seat_text(text: &str) -> String {
    let words: Vec<(usize, usize)> = word_spans(text);
    if words.is_empty() {
        return text.to_owned();
    }
    let mut replacements: Vec<Option<String>> = vec![None; words.len()];
    for (index, (start, end)) in words.iter().enumerate() {
        let word = &text[*start..*end];
        let next = words.get(index + 1).map(|(start, end)| &text[*start..*end]);
        let previous = index.checked_sub(1).map(|index| {
            let (start, end) = words[index];
            &text[start..end]
        });
        let lower = word.to_ascii_lowercase();
        let next_lower = next.map(str::to_ascii_lowercase);
        match lower.as_str() {
            "lead" | "leads" => {
                if next_lower.as_deref() == Some("to") {
                    continue;
                }
                let plural = lower == "leads";
                let replacement = if plural { "orchestrators" } else { "orchestrator" };
                let replacement = match word {
                    "Lead" => capitalise(replacement),
                    "LEAD" => replacement.to_ascii_uppercase(),
                    _ => replacement.to_owned(),
                };
                replacements[index] = Some(replacement);
            }
            "worker" | "workers" => {
                let replacement = if lower == "workers" { "threads" } else { "thread" };
                let replacement = match word {
                    "Worker" | "Workers" => capitalise(replacement),
                    "WORKER" | "WORKERS" => replacement.to_ascii_uppercase(),
                    _ => replacement.to_owned(),
                };
                replacements[index] = Some(replacement);
            }
            _ => {}
        }
        // "a lead decides" reads "an orchestrator decides".
        if lower == "lead"
            && matches!(previous, Some("a" | "A"))
            && let Some(previous_index) = index.checked_sub(1)
            && let (start, end) = words[previous_index]
        {
            replacements[previous_index] =
                Some(if &text[start..end] == "A" { "An".to_owned() } else { "an".to_owned() });
        }
    }
    if replacements.iter().all(Option::is_none) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (index, (start, end)) in words.iter().enumerate() {
        out.push_str(&text[cursor..*start]);
        match &replacements[index] {
            Some(replacement) => out.push_str(replacement),
            None => out.push_str(&text[*start..*end]),
        }
        cursor = *end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// The byte spans of the ASCII-word runs in `text`.
fn word_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (index, ch) in text.char_indices() {
        if ch.is_ascii_alphabetic() {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(begin) = start.take() {
            spans.push((begin, index));
        }
    }
    if let Some(begin) = start {
        spans.push((begin, text.len()));
    }
    spans
}

fn capitalise(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Db;
    use tempfile::tempdir;

    fn project(key: &str, org: &str, name: &str) -> ProjectIdentity {
        ProjectIdentity { key: key.to_owned(), org: org.to_owned(), name: name.to_owned() }
    }

    fn seed_session(db: &Db, org: &str, project: &str, label: &str, body: impl Into<Value>) {
        let body: Value = body.into();
        let txn = db.database().begin_write().expect("begin");
        {
            let mut table = txn.open_table(SESSIONS).expect("sessions");
            table
                .insert((org, project, label), serde_json::to_vec(&body).unwrap().as_slice())
                .expect("insert session");
        }
        txn.commit().expect("commit");
    }

    fn seed_dynamic(db: &Db, project_key: &str, label: &str, body: impl Into<Value>) {
        let body: Value = body.into();
        let txn = db.database().begin_write().expect("begin");
        {
            let mut table = txn.open_table(DYNAMIC_WORKERS).expect("dynamic");
            table
                .insert((project_key, label), serde_json::to_vec(&body).unwrap().as_slice())
                .expect("insert dynamic");
        }
        txn.commit().expect("commit");
    }

    fn seed_row(
        db: &Db,
        definition: TableDefinition<&str, &[u8]>,
        key: &str,
        body: impl Into<Value>,
    ) {
        let body: Value = body.into();
        let txn = db.database().begin_write().expect("begin");
        {
            let mut table = txn.open_table(definition).expect("table");
            table.insert(key, serde_json::to_vec(&body).unwrap().as_slice()).expect("insert row");
        }
        txn.commit().expect("commit");
    }

    fn read_session(db: &Db, org: &str, project: &str, label: &str) -> Option<Value> {
        let txn = db.database().begin_read().expect("read");
        let table = txn.open_table(SESSIONS).expect("sessions");
        table
            .get((org, project, label))
            .expect("get")
            .map(|value| serde_json::from_slice(value.value()).expect("decode"))
    }

    fn session_labels(db: &Db) -> Vec<(String, String, String)> {
        let txn = db.database().begin_read().expect("read");
        let table = txn.open_table(SESSIONS).expect("sessions");
        table
            .iter()
            .expect("iter")
            .map(|entry| {
                let (key, _) = entry.expect("row");
                let (org, project, label) = key.value();
                (org.to_owned(), project.to_owned(), label.to_owned())
            })
            .collect()
    }

    fn projects() -> [ProjectIdentity; 1] {
        [ProjectIdentity {
            key: "catalog-key".to_owned(),
            org: "Busytools".to_owned(),
            name: "forge".to_owned(),
        }]
    }

    /// The one store the spec's test list seeds: a project seat under
    /// `lead`, a dynamic thread row, a task waiting on `lead`, a task with
    /// `lead_verified`, a history row with `By::Seat("lead")`, a handoff
    /// key and its `record.slot`, and a review author blob. Every one loads
    /// under the `orchestrator` forms, with exactly one project-seat row.
    #[test]
    fn a_lead_seeded_store_loads_as_orchestrator() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({
                "session_id": "s-seat",
                "charter": "Lead the project. Workers report to the lead.",
            }),
        );
        seed_dynamic(
            &db,
            "catalog-key",
            "steward",
            serde_json::json!({
                "project_key": "catalog-key",
                "label": "steward",
                "charter": "The lead's worker.",
                "kick": "ask the lead",
                "resume_kick": null,
                "interactive": false,
            }),
        );
        seed_row(
            &db,
            TASKS,
            "forge\u{0}t-1",
            serde_json::json!({
                "id": "t-1",
                "project_name": "forge",
                "subject": "wait",
                "status": "waiting",
                "owner": {"org": "Busytools", "project": "forge", "label": "lead"},
                "waiting_on": {"kind": "lead", "question": "go?"},
                "evidence": {"lead_verified": "checked"},
            }),
        );
        seed_row(
            &db,
            TASK_ARCHIVE,
            "forge\u{0}t-2",
            serde_json::json!({
                "id": "t-2",
                "project_name": "forge",
                "subject": "archived",
                "status": "completed",
                "owner": {"org": "Busytools", "project": "forge", "label": "lead"},
                "evidence": {"lead_verified": "checked"},
            }),
        );
        seed_row(
            &db,
            TASK_HISTORY,
            "forge\u{0}t-1\u{0}0000000000000000000000000000000000000001",
            serde_json::json!({
                "task_id": "t-1",
                "project_name": "forge",
                "from": null,
                "to": "waiting",
                "at": {"secs_since_epoch": 1, "nanos_since_epoch": 0},
                "by": {"seat": {"org": "Busytools", "project": "forge", "label": "lead"}},
            }),
        );
        seed_row(
            &db,
            HANDOFFS,
            "Busytools\u{0}forge\u{0}lead\u{0}2026-01-01T00:00:00Z\u{0}s-new",
            serde_json::json!({
                "record": {
                    "slot": {"org": "Busytools", "project": "forge", "label": "lead"},
                    "at": "2026-01-01T00:00:00Z",
                    "to": "s-new",
                },
                "predecessor_reads": [],
            }),
        );
        let txn = db.database().begin_write().expect("begin");
        {
            let mut table = txn.open_table(REVIEW_THREADS).expect("threads");
            let body = serde_json::json!([{
                "id": "th-1",
                "anchor": {"path": "a.rs", "line": 1, "side": "new"},
                "comments": [{
                    "author": {"Agent": {"label": "lead"}},
                    "text": "ok",
                    "at": "2026-01-01T00:00:00Z",
                }],
                "status": "open",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z",
            }]);
            table
                .insert(("forge", "branch"), serde_json::to_vec(&body).unwrap().as_slice())
                .expect("insert thread");
        }
        txn.commit().expect("commit");

        let outcome = migrate_reserved_label(&db, &projects()).expect("migration");
        assert!(!outcome.already_applied);
        assert_eq!(outcome.sessions_rewritten, 1, "the seat row was re-keyed");
        assert_eq!(outcome.dynamic_rewritten, 1, "the dynamic row's text was rewritten");
        assert!(outcome.other_rows_rewritten >= 5, "task, archive, history, handoff, review");

        let seat = read_session(&db, "Busytools", "forge", "orchestrator").expect("re-keyed seat");
        assert_eq!(seat["session_id"], "s-seat", "the occupant survives the re-key");
        let charter = seat["charter"].as_str().expect("charter");
        assert!(!charter.contains("Lead the project"), "charter rewritten: {charter}");
        assert!(charter.contains("orchestrator"), "charter names the orchestrator: {charter}");
        assert!(
            session_labels(&db).iter().filter(|(_, _, label)| label == "orchestrator").count() == 1,
            "exactly one project-seat row",
        );

        let txn = db.database().begin_read().expect("read");
        let tasks = txn.open_table(TASKS).expect("tasks");
        let task: Value =
            serde_json::from_slice(tasks.get("forge\u{0}t-1").unwrap().unwrap().value()).unwrap();
        assert_eq!(task["owner"]["label"], "orchestrator");
        assert_eq!(task["waiting_on"]["kind"], "orchestrator");
        assert_eq!(task["evidence"]["orchestrator_verified"], "checked");
        assert!(task["evidence"].get("lead_verified").is_none());

        let history = txn.open_table(TASK_HISTORY).expect("history");
        let transition: Value = serde_json::from_slice(
            history
                .get("forge\u{0}t-1\u{0}0000000000000000000000000000000000000001")
                .unwrap()
                .unwrap()
                .value(),
        )
        .unwrap();
        assert_eq!(transition["by"]["seat"]["label"], "orchestrator");

        let handoffs = txn.open_table(HANDOFFS).expect("handoffs");
        let key = "Busytools\u{0}forge\u{0}orchestrator\u{0}2026-01-01T00:00:00Z\u{0}s-new";
        let handoff: Value = serde_json::from_slice(handoffs.get(key).unwrap().unwrap().value())
            .expect("the handoff re-keyed");
        assert_eq!(handoff["record"]["slot"]["label"], "orchestrator");

        let threads = txn.open_table(REVIEW_THREADS).expect("threads");
        let review: Value =
            serde_json::from_slice(threads.get(("forge", "branch")).unwrap().unwrap().value())
                .unwrap();
        assert_eq!(review[0]["comments"][0]["author"]["Agent"]["label"], "orchestrator");

        let stamp = applied_at(&db).expect("applied at").expect("stamped");
        time::OffsetDateTime::parse(&stamp, &time::format_description::well_known::Rfc3339)
            .expect("the stamp is RFC 3339");

        let again = migrate_reserved_label(&db, &projects()).expect("second run");
        assert!(again.already_applied, "a stamped store is left alone");
    }

    /// A thread that used `orchestrator` before the cut moves to a legacy
    /// label. A session row and a dynamic row for the same seat are paired;
    /// a second project's candidate takes the next number.
    #[test]
    fn orchestrator_labelled_threads_are_paired_and_numbered_in_counter_order() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-seat"}),
        );
        seed_session(
            &db,
            "Busytools",
            "forge",
            "orchestrator",
            serde_json::json!({"session_id": "s-thread"}),
        );
        seed_dynamic(
            &db,
            "catalog-key",
            "orchestrator",
            serde_json::json!({
                "project_key": "catalog-key",
                "label": "orchestrator",
                "charter": "a thread",
                "interactive": false,
            }),
        );
        seed_session(
            &db,
            "Busytools",
            "other",
            "orchestrator",
            serde_json::json!({"session_id": "s-other"}),
        );
        let projects = [project("catalog-key", "Busytools", "forge")];

        let outcome = migrate_reserved_label(&db, &projects).expect("migration");
        assert_eq!(outcome.renamed.len(), 3, "both forge rows and the other project's");

        let labels = session_labels(&db);
        assert!(
            labels.contains(&(
                "Busytools".to_owned(),
                "forge".to_owned(),
                "orchestrator-legacy-1".to_owned()
            )),
            "the paired seat is numbered once: {labels:?}",
        );
        assert!(
            labels.contains(&(
                "Busytools".to_owned(),
                "other".to_owned(),
                "orchestrator-legacy-2".to_owned()
            )),
            "the next seat takes the next number: {labels:?}",
        );
        assert!(
            labels.iter().filter(|(_, _, label)| label == "orchestrator").count() == 1,
            "still exactly one project-seat row: {labels:?}",
        );
        let txn = db.database().begin_read().expect("read");
        let dynamic = txn.open_table(DYNAMIC_WORKERS).expect("dynamic");
        assert!(
            dynamic.get(("catalog-key", "orchestrator-legacy-1")).unwrap().is_some(),
            "the dynamic row pairs with its session row",
        );
    }

    /// A collision the renames cannot resolve aborts with both rows named.
    #[test]
    fn an_unresolvable_collision_aborts_naming_the_rows() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-seat"}),
        );
        seed_session(
            &db,
            "Busytools",
            "forge",
            "orchestrator",
            serde_json::json!({"session_id": "s-thread"}),
        );
        seed_session(
            &db,
            "Busytools",
            "forge",
            "orchestrator-legacy-1",
            serde_json::json!({"session_id": "s-occupied"}),
        );

        let error = migrate_reserved_label(&db, &projects()).expect_err("the collision aborts");
        let message = error.to_string();
        assert!(
            message.contains("orchestrator label collision: orchestrator-legacy-1"),
            "the message names the label: {message}",
        );
        assert!(
            message.contains("sessions:Busytools/forge/orchestrator")
                && message.contains("sessions:Busytools/forge/orchestrator-legacy-1"),
            "both rows are named: {message}",
        );
    }

    /// A fresh store has no seat rows: the migration is a no-op that still
    /// stamps itself.
    #[test]
    fn a_fresh_store_is_a_no_op_and_is_stamped() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        let outcome = migrate_reserved_label(&db, &projects()).expect("migration");
        assert!(!outcome.already_applied);
        assert_eq!(outcome.sessions_rewritten, 0);
        assert_eq!(outcome.skipped, 0);
        assert!(applied_at(&db).expect("stamp").is_some());
    }

    /// An undecodable row is skipped and reported, exempt from the
    /// postcondition; the rows around it still migrate.
    #[test]
    fn an_undecodable_row_is_skipped_and_exempt() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        {
            let txn = db.database().begin_write().expect("begin");
            {
                let mut table = txn.open_table(SESSIONS).expect("sessions");
                table
                    .insert(("Busytools", "forge", "lead"), "not a session".as_bytes())
                    .expect("insert corrupt row");
            }
            txn.commit().expect("commit");
        }
        seed_session(
            &db,
            "Busytools",
            "other",
            "lead",
            serde_json::json!({"session_id": "s-other"}),
        );

        let outcome = migrate_reserved_label(&db, &projects()).expect("the migration completes");
        assert_eq!(outcome.skipped, 1, "the undecodable row is reported");
        assert!(
            read_session(&db, "Busytools", "other", "orchestrator").is_some(),
            "the readable seat row still migrates",
        );
        {
            let txn = db.database().begin_read().expect("read");
            let table = txn.open_table(SESSIONS).expect("sessions");
            assert!(
                table.get(("Busytools", "forge", "lead")).unwrap().is_some(),
                "the skipped row is left as it was",
            );
        }
    }

    #[test]
    fn seat_text_rewrites_the_vocabulary_and_keeps_its_verbs() {
        assert_eq!(
            rewrite_seat_text("The lead's workers report to the lead."),
            "The orchestrator's threads report to the orchestrator."
        );
        assert_eq!(
            rewrite_seat_text("A lead decides; another lead leads to the same place."),
            "An orchestrator decides; another orchestrator leads to the same place."
        );
        assert_eq!(
            rewrite_seat_text("Workers build; subagents review."),
            "Threads build; subagents review."
        );
        assert_eq!(rewrite_seat_text("leading with a patch"), "leading with a patch");
    }
}
