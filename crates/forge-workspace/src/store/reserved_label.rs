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
//! either lands the migration whole or changes nothing.
//!
//! **Every seat-bearing row is rewritten, the durable families included.**
//! A cron, Gotify or Slack row whose `team_role` still read `Some("orchestrator")`
//! would name the project seat once the seat takes that label: a fire would
//! land on the orchestrator's slot and a delivery in its chat, and the
//! legacy seat's own teardown would never remove it. So the durable rows move
//! with the thread they belong to, inside the same transaction, and the
//! ledger (`task_chases`) is re-keyed on its subject. The rollout still
//! recomposes each seat's lists, but it does so from rows that already name
//! the right seat.
//!
//! The collision set is derived from every table that stores a seat label,
//! not only from `sessions` and `dynamic_workers`: a thread labelled
//! `orchestrator` whose own row was gone before the upgrade still owns tasks,
//! history, handoffs and reviews, and those must not silently become the
//! project seat's. Such a project gets a legacy label of its own so its
//! history is preserved and attributed to a label no live seat claims.
//!
//! A follow-up version, `reserved_label_v2`, then rewrites the `lead` forms
//! the first pass skipped where they can be identified: the identifier
//! guard left an address ending `/lead` in place, and the verb rule read a
//! backticked or bare label as the start of `lead with`. It rewrites the
//! spawn text and the stored cron prompts, which fire as a turn, in its own
//! transaction and under its own stamp; see [`migrate_lead_forms`] for what
//! it leaves and why.
//!
//! Records are exempt: handoff briefs, task and history prose, and review
//! prose keep their wording, and only their structured label fields
//! belonged to the first pass.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, anyhow};
use redb::{ReadableTable, TableDefinition};
use serde_json::Value;

use super::sessions::ProjectIdentity;
use super::{Db, MIGRATION_VERSIONS, sessions};

const SESSIONS: TableDefinition<(&str, &str, &str), &[u8]> = TableDefinition::new("sessions");
const DYNAMIC_WORKERS: TableDefinition<(&str, &str), &[u8]> =
    TableDefinition::new("dynamic_workers");
const HANDOFFS: TableDefinition<&str, &[u8]> = TableDefinition::new("handoffs");
const TASKS: TableDefinition<&str, &[u8]> = TableDefinition::new("tasks");
const TASK_ARCHIVE: TableDefinition<&str, &[u8]> = TableDefinition::new("tasks_archive");
const TASK_HISTORY: TableDefinition<&str, &[u8]> = TableDefinition::new("task_history");
const REVIEW_THREADS: TableDefinition<(&str, &str), &[u8]> = TableDefinition::new("review_threads");
const REVIEWS: TableDefinition<(&str, &str), &[u8]> = TableDefinition::new("reviews");
const TASK_CHASES: TableDefinition<&str, &[u8]> = TableDefinition::new("task_chases");
const CRONS: TableDefinition<&str, &[u8]> = TableDefinition::new("crons");
const GOTIFY_SUBS: TableDefinition<[u8; 16], &[u8]> = TableDefinition::new("subscriptions");
const SLACK_SUBS: TableDefinition<[u8; 16], &[u8]> = TableDefinition::new("slack_subscriptions");
const SLACK_THREADS: TableDefinition<&str, &str> = TableDefinition::new("slack_threads");
const SLACK_THREAD_DELIVERIES: TableDefinition<&str, &str> =
    TableDefinition::new("slack_thread_deliveries");
const SLACK_OWN_POST_OWNERS: TableDefinition<&str, &[u8]> =
    TableDefinition::new("slack_own_post_owners");

/// The literal key this migration stamps into `migration_versions`.
pub const RESERVED_LABEL_MIGRATION: &str = "reserved_label_v1";

/// The literal key the follow-up migration stamps into
/// `migration_versions`.
pub const LEAD_FORMS_MIGRATION: &str = "reserved_label_v2";

/// The pre-cut label a project seat's stored row carried.
const OLD_SEAT_LABEL: &str = "lead";

/// The prefix a colliding thread label is moved under.
pub(crate) const LEGACY_PREFIX: &str = "orchestrator-legacy-";

/// A row names the legacy thread label `orchestrator` in a project the
/// pre-scan could not give a legacy name. The rewrite must stop: leaving the
/// literal in place would hand the row to the project seat.
#[derive(Debug)]
struct UnmappableSeat(String);

impl std::fmt::Display for UnmappableSeat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for UnmappableSeat {}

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
    /// Rows that would not decode. They are logged and exempt from the
    /// postcondition; one already sitting on the project seat's future key
    /// is re-keyed to its legacy label rather than overwritten.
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

/// The reasons a pass that ran withheld its stamp; a stamped pass reports
/// none. The next boot retries a pending pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LeadFormsPending {
    /// A stored session or dynamic row still carries the old seat label as
    /// `lead`, `Lead` or `LEAD` - the spellings the rewrite matches - so
    /// the bare and backticked label forms may name that live thread and
    /// were skipped.
    pub label_forms: bool,
    /// `crons` exists but this build cannot read it - another key or value
    /// type, or a storage error - so its prompts were left as they are.
    pub crons_unreadable: bool,
}

impl LeadFormsPending {
    /// Whether any reason withheld the stamp.
    pub fn any(self) -> bool {
        self.label_forms || self.crons_unreadable
    }
}

/// What the follow-up migration changed, for the boot's report.
#[derive(Debug, Default)]
pub struct LeadFormsOutcome {
    /// The version row was already there: nothing ran.
    pub already_applied: bool,
    /// Session rows whose stored text the pass changed.
    pub sessions_rewritten: usize,
    /// Dynamic rows whose stored text the pass changed.
    pub dynamic_rewritten: usize,
    /// Cron rows whose stored prompt the pass changed.
    pub crons_rewritten: usize,
    /// Rows that would not decode. They are logged and exempt from the
    /// postcondition.
    pub skipped: usize,
    /// The reasons the pass withheld its stamp; `Default` when it stamped.
    pub pending: LeadFormsPending,
}

/// When the follow-up pass completed and stamped. A pending pass has no
/// stamp and retries next boot; a store stamped here is skipped.
pub fn lead_forms_applied_at(db: &Db) -> anyhow::Result<Option<String>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(MIGRATION_VERSIONS) {
        Ok(table) => table,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Some(value) = table.get(LEAD_FORMS_MIGRATION)? else {
        return Ok(None);
    };
    Ok(Some(value.value().to_owned()))
}

/// Run the follow-up pass until it can stamp: rewrite the `lead` seat
/// references the first pass skipped.
///
/// The first pass treated any word glued to `/` as an identifier and read
/// a label followed by a verb phrase as the verb, so an address like
/// `Busytools/forge/lead` or `label lead) with the verdict` kept the dead
/// label. Its stamp blocks a re-run, hence this second version.
///
/// It re-runs only the `lead` rules the first pass got wrong, never the
/// whole vocabulary. The generic senses stay here: the verb and compound
/// forms the first pass also kept (`Lead with strength`, `lead-in`), and
/// phrases its rules would have moved but that name no seat (`tech lead`,
/// `crawler workers`). Re-running the first pass's rules would rewrite the
/// last two: its lead rule rewrites tech lead and its worker rule rewrites
/// crawler workers.
///
/// A cron's stored prompt is rewritten too: it fires as a turn, so a dead
/// address inside one fails at fire time exactly like a kick.
///
/// A pass that cannot know its text is clean withholds its stamp, and the
/// next boot retries it. That is a stored thread still carrying the old
/// seat label as `lead`, `Lead` or `LEAD` - the spellings the rewrite
/// matches - which leaves the bare and backticked forms ambiguous, and a
/// `crons` table this build cannot read. The label scan is store-wide: a
/// bare label carries no project, so the ambiguity cannot be scoped to one
/// project's rows.
///
/// The label case clears when the row is gone. `agents__despawn` and a
/// Projects-pane per-row close both go through `teardown_thread`, which
/// deletes the stored session row through `sessions::delete`; a despawn
/// with no live entry deletes the row directly. Resume, `Command::Cancel`,
/// the orchestrator-close cascade and a failed-spawn dismissal keep the
/// row, so a live thread that keeps the old label keeps the pass pending
/// indefinitely - the accepted steady state. Two shapes have no clearing
/// path of their own and are equally accepted as steady pending: a
/// session row whose project left the config, and an undecodable row whose
/// key carries the old label. Removing such a row by hand is the only way
/// to let the pass stamp. A `dynamic_workers` row in a project that left
/// the config used to be a third: the boot retires the table after this
/// pass runs, so that row clears and the next boot can stamp.
///
/// The crons-pending case has no automatic clearing path either: the table
/// is unreadable to this build (another key or value type, or a storage
/// fault), and it keeps the pass pending with a warning each boot until a
/// build that reads the table runs, the table is dropped, or a compatible
/// store is restored - the accepted steady state.
///
/// The path form needs its project to resolve against the boot's
/// `forge.toml` identities. A seat naming a project removed from the
/// config is left as it is - a segment that is no configured project is
/// indistinguishable from a non-seat path like `docs/lead`. The pass
/// stamps on the first boot with no pending reason, so a later config
/// change does not revisit that form: rewriting it needs the
/// `reserved_label_v2` row cleared or a pre-migration store restored.
pub fn migrate_lead_forms(
    db: &Db,
    projects: &[ProjectIdentity],
) -> anyhow::Result<LeadFormsOutcome> {
    if lead_forms_applied_at(db)?.is_some() {
        return Ok(LeadFormsOutcome { already_applied: true, ..LeadFormsOutcome::default() });
    }
    let rows = read_lead_forms_rows(db)?;
    let plan = build_lead_forms_plan(&rows, projects)?;
    apply_lead_forms(db, &plan, projects)
}

/// The three tables the follow-up rewrites, read once: sessions,
/// dynamic_workers and crons. Nothing else is opened, so an unrelated
/// table's read failure cannot abort this pass.
struct LeadFormsRows {
    sessions: Vec<((String, String, String), Vec<u8>)>,
    dynamic: Vec<((String, String), Vec<u8>)>,
    crons: Vec<(String, Vec<u8>)>,
    /// Whether each table existed when the store was read. A write
    /// transaction creates a table it opens, so the postcondition must not
    /// open an absent one: it would recreate `dynamic_workers`, and once
    /// the retirement marker is written the drop never removes that empty
    /// table again.
    sessions_present: bool,
    dynamic_present: bool,
    crons_present: bool,
    /// `crons` exists but this build cannot read it - another key or value
    /// type, or a storage error. Its rows are left as they are and exempt
    /// from the postcondition.
    crons_unreadable: bool,
}

/// Read the three tables the follow-up rewrites.
///
/// A sessions or dynamic_workers read failure is returned as an error: a
/// dynamic row can itself carry the old seat label, so without it the
/// label decision cannot be made safely and the pass must not run (the
/// boot warns and retries). A crons failure is the pending case: cron
/// prompts are the only thing it hides, so the pass rewrites what it can
/// and withholds its stamp.
fn read_lead_forms_rows(db: &Db) -> anyhow::Result<LeadFormsRows> {
    let txn = db.database().begin_read()?;
    let mut sessions = Vec::new();
    let mut sessions_present = false;
    match txn.open_table(SESSIONS) {
        Ok(table) => {
            sessions_present = true;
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
    let mut dynamic_present = false;
    match txn.open_table(DYNAMIC_WORKERS) {
        Ok(table) => {
            dynamic_present = true;
            for entry in table.iter()? {
                let (key, value) = entry?;
                let (project_key, label) = key.value();
                dynamic.push(((project_key.to_owned(), label.to_owned()), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => return Err(error.into()),
    }
    let mut crons = Vec::new();
    let mut crons_present = false;
    let mut crons_unreadable = false;
    match txn.open_table(CRONS) {
        Ok(table) => {
            crons_present = true;
            // redb type-checks at open: a table written under another key
            // or value type is rejected there with TableTypeMismatch. A
            // storage error can still surface while iterating; either way
            // the table is unreadable by this build and the pass is
            // pending.
            let read = || -> anyhow::Result<Vec<(String, Vec<u8>)>> {
                let mut rows = Vec::new();
                for entry in table.iter()? {
                    let (key, value) = entry?;
                    rows.push((key.value().to_owned(), value.value().to_vec()));
                }
                Ok(rows)
            };
            match read() {
                Ok(rows) => crons = rows,
                Err(error) => {
                    log_crons_unreadable_read(&error);
                    crons_unreadable = true;
                }
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            log_crons_unreadable_open(&error);
            crons_unreadable = true;
        }
    }
    Ok(LeadFormsRows {
        sessions,
        dynamic,
        crons,
        sessions_present,
        dynamic_present,
        crons_present,
        crons_unreadable,
    })
}

/// One stored field the pass rewrote, kept so the boot can log both texts.
struct TextRewrite {
    field: &'static str,
    before: String,
    after: String,
}

/// One row the pass rewrites: its key, the bytes to store, and the field
/// changes it carries. Keys never move in this pass.
struct RowChange<K> {
    key: K,
    value: Vec<u8>,
    rewrites: Vec<TextRewrite>,
}

/// A crons table rejected at open: only a type mismatch gets the
/// type-specific sentence, anything else says it could not be read.
fn log_crons_unreadable_open(error: &redb::TableError) {
    let message = match error {
        redb::TableError::TableTypeMismatch { .. } => {
            "the crons table exists under a type this build does not read; its prompts are left \
             as they are and the pass will not stamp"
        }
        _ => {
            "the crons table could not be read; its prompts are left as they are and the pass \
             will not stamp"
        }
    };
    tracing::warn!(
        target: "forge_workspace::store::reserved_label",
        event_name = "lead_forms_crons_unreadable",
        table = "crons",
        %error,
        %message,
    );
}

/// A crons read that failed while iterating: the table could not be read.
fn log_crons_unreadable_read(error: &anyhow::Error) {
    tracing::warn!(
        target: "forge_workspace::store::reserved_label",
        event_name = "lead_forms_crons_unreadable",
        table = "crons",
        %error,
        "the crons table could not be read; its prompts are left as they are and the pass will \
         not stamp",
    );
}

/// The rows the follow-up rewrites: the two that store spawn text and the
/// crons.
struct LeadFormsPlan {
    sessions: Vec<RowChange<(String, String, String)>>,
    dynamic: Vec<RowChange<(String, String)>>,
    crons: Vec<RowChange<String>>,
    skipped: usize,
    /// `crons` exists but this build cannot read it; its rows are exempt
    /// from the postcondition.
    crons_unreadable: bool,
    /// The tables that existed when the store was read, carried so the
    /// postcondition never opens, and so creates, an absent one.
    sessions_present: bool,
    dynamic_present: bool,
    crons_present: bool,
    /// Whether the bare-label and backticked forms may move. A stored row
    /// still labelled `lead`, `Lead` or `LEAD` makes a bare or backticked
    /// `lead` ambiguous between that live thread and the dead project
    /// seat, so the pass skips those forms whole; the path form stays
    /// because a label cannot contain `/`.
    label_forms: bool,
    /// The reasons this pass withholds its stamp.
    pending: LeadFormsPending,
}

/// The stored rows whose own key still carries the old seat label as
/// `lead`, `Lead` or `LEAD`. Only those three block the label forms: any
/// other casing is not a spelling the rewrite matches, so it cannot make
/// a `label lead` mention ambiguous. The scan is store-wide because a bare
/// label carries no project: `label lead` in one project's text may name a
/// thread in any of them, so the ambiguity cannot be scoped to one.
fn stored_old_seat_label_rows(rows: &LeadFormsRows) -> Vec<String> {
    let matches = |label: &str| matches!(label, "lead" | "Lead" | "LEAD");
    let mut out = Vec::new();
    for ((org, project, label), _) in &rows.sessions {
        if matches(label) {
            out.push(format!("sessions:{org}/{project}/{label}"));
        }
    }
    for ((project_key, label), _) in &rows.dynamic {
        if matches(label) {
            out.push(format!("dynamic_workers:{project_key}/{label}"));
        }
    }
    out
}

fn build_lead_forms_plan(
    rows: &LeadFormsRows,
    projects: &[ProjectIdentity],
) -> anyhow::Result<LeadFormsPlan> {
    let ambiguous = stored_old_seat_label_rows(rows);
    let label_forms = ambiguous.is_empty();
    if !label_forms {
        tracing::warn!(
            target: "forge_workspace::store::reserved_label",
            event_name = "lead_forms_label_ambiguity",
            rows = %ambiguous.join(", "),
            "a stored thread still carries the old seat label as `lead`, `Lead` or `LEAD`, so a \
             bare or backticked `lead` may name it; the label rewrites are skipped and the pass \
             withholds its stamp until the row is gone",
        );
    }
    let pending =
        LeadFormsPending { label_forms: !label_forms, crons_unreadable: rows.crons_unreadable };
    let mut plan = LeadFormsPlan {
        sessions: Vec::new(),
        dynamic: Vec::new(),
        crons: Vec::new(),
        skipped: 0,
        crons_unreadable: rows.crons_unreadable,
        sessions_present: rows.sessions_present,
        dynamic_present: rows.dynamic_present,
        crons_present: rows.crons_present,
        label_forms,
        pending,
    };
    for ((org, project, label), bytes) in &rows.sessions {
        let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else {
            tracing::warn!(
                target: "forge_workspace::store::reserved_label",
                event_name = "lead_forms_row_skipped",
                table = "sessions",
                key = %format!("{org}/{project}/{label}"),
                "skipping a session row that failed to decode",
            );
            plan.skipped += 1;
            continue;
        };
        let mut rewrites = Vec::new();
        if rewrite_spawn_lead_references(&mut value, projects, plan.label_forms, &mut rewrites) {
            plan.sessions.push(RowChange {
                key: (org.clone(), project.clone(), label.clone()),
                value: serde_json::to_vec(&value).context("encode the migrated session record")?,
                rewrites,
            });
        }
    }
    for ((project_key, label), bytes) in &rows.dynamic {
        let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else {
            tracing::warn!(
                target: "forge_workspace::store::reserved_label",
                event_name = "lead_forms_row_skipped",
                table = "dynamic_workers",
                key = %format!("{project_key}/{label}"),
                "skipping a dynamic worker row that failed to decode",
            );
            plan.skipped += 1;
            continue;
        };
        let mut rewrites = Vec::new();
        if rewrite_spawn_lead_references(&mut value, projects, plan.label_forms, &mut rewrites) {
            plan.dynamic.push(RowChange {
                key: (project_key.clone(), label.clone()),
                value: serde_json::to_vec(&value).context("encode the migrated dynamic row")?,
                rewrites,
            });
        }
    }
    for (key, bytes) in &rows.crons {
        let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else {
            tracing::warn!(
                target: "forge_workspace::store::reserved_label",
                event_name = "lead_forms_row_skipped",
                table = "crons",
                key = %key,
                "skipping a cron row that failed to decode",
            );
            plan.skipped += 1;
            continue;
        };
        let Some(Value::String(prompt)) = value.get("prompt").cloned() else {
            continue;
        };
        let rewritten = rewrite_lead_references(&prompt, projects, plan.label_forms);
        if rewritten != prompt {
            set_string(&mut value, &["prompt"], &rewritten);
            plan.crons.push(RowChange {
                key: key.clone(),
                value: serde_json::to_vec(&value).context("encode the migrated cron")?,
                rewrites: vec![TextRewrite { field: "prompt", before: prompt, after: rewritten }],
            });
        }
    }
    Ok(plan)
}

/// Rewrite the skipped `lead` forms in a stored row's spawn text, keeping
/// each field's before and after. Returns whether anything changed.
fn rewrite_spawn_lead_references(
    value: &mut Value,
    projects: &[ProjectIdentity],
    label_forms: bool,
    rewrites: &mut Vec<TextRewrite>,
) -> bool {
    let mut changed = false;
    for field in ["charter", "kick", "resume_kick"] {
        let Some(Value::String(text)) = value.get(field).cloned() else {
            continue;
        };
        let rewritten = rewrite_lead_references(&text, projects, label_forms);
        if rewritten != text {
            set_string(value, &[field], &rewritten);
            rewrites.push(TextRewrite { field, before: text, after: rewritten });
            changed = true;
        }
    }
    changed
}

fn apply_lead_forms(
    db: &Db,
    plan: &LeadFormsPlan,
    projects: &[ProjectIdentity],
) -> anyhow::Result<LeadFormsOutcome> {
    let timestamp = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .context("format the lead-forms migration's applied_at")?;
    let txn = db.database().begin_write()?;
    {
        if !plan.sessions.is_empty() {
            let mut table = txn.open_table(SESSIONS)?;
            for change in &plan.sessions {
                table.insert(
                    (change.key.0.as_str(), change.key.1.as_str(), change.key.2.as_str()),
                    change.value.as_slice(),
                )?;
            }
        }
        if !plan.dynamic.is_empty() {
            let mut table = txn.open_table(DYNAMIC_WORKERS)?;
            for change in &plan.dynamic {
                table.insert(
                    (change.key.0.as_str(), change.key.1.as_str()),
                    change.value.as_slice(),
                )?;
            }
        }
        if !plan.crons.is_empty() {
            let mut table = txn.open_table(CRONS)?;
            for change in &plan.crons {
                table.insert(change.key.as_str(), change.value.as_slice())?;
            }
        }
        check_lead_forms_postcondition(&txn, plan, projects)?;
        // **A pass that knows it left a rewriteable form does not stamp.**
        // The path forms it did rewrite stay (they are idempotent), and the
        // next boot retries the rest with fresh evidence.
        if !plan.pending.any() {
            let mut versions = txn.open_table(MIGRATION_VERSIONS)?;
            versions.insert(LEAD_FORMS_MIGRATION, timestamp.as_str())?;
        }
    }
    txn.commit().context("commit the lead-forms migration")?;
    log_lead_forms_rewrites(plan);
    Ok(LeadFormsOutcome {
        already_applied: false,
        sessions_rewritten: plan.sessions.len(),
        dynamic_rewritten: plan.dynamic.len(),
        crons_rewritten: plan.crons.len(),
        skipped: plan.skipped,
        pending: plan.pending,
    })
}

/// Log every rewritten field, both texts, after the transaction committed.
/// A planned change that never landed is not logged as one.
fn log_lead_forms_rewrites(plan: &LeadFormsPlan) {
    for change in &plan.sessions {
        let (org, project, label) = &change.key;
        log_row_rewrites("sessions", &format!("{org}/{project}/{label}"), &change.rewrites);
    }
    for change in &plan.dynamic {
        let (project_key, label) = &change.key;
        log_row_rewrites("dynamic_workers", &format!("{project_key}/{label}"), &change.rewrites);
    }
    for change in &plan.crons {
        log_row_rewrites("crons", &change.key, &change.rewrites);
    }
}

fn log_row_rewrites(table: &'static str, key: &str, rewrites: &[TextRewrite]) {
    for rewrite in rewrites {
        tracing::info!(
            target: "forge_workspace::store::reserved_label",
            event_name = "lead_forms_row_rewritten",
            table,
            %key,
            field = rewrite.field,
            before = %rewrite.before,
            after = %rewrite.after,
            "rewrote a stored seat reference",
        );
    }
}

/// The postcondition, read back inside the same transaction, for a pass
/// that may stamp: no decodable row's spawn text or cron prompt still
/// carries a path-form seat address whose project resolves against the
/// boot's configured identities, and no bare or backticked label form
/// remains while the label pass is live. The label forms are accepted only
/// when a stored thread still carries the old seat label as one of the
/// three spellings - the pending case, which withholds the stamp and
/// retries next boot.
fn check_lead_forms_postcondition(
    txn: &redb::WriteTransaction,
    plan: &LeadFormsPlan,
    projects: &[ProjectIdentity],
) -> anyhow::Result<()> {
    let mut failures: Vec<String> = Vec::new();
    if plan.sessions_present {
        let table = txn.open_table(SESSIONS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            if spawn_text_names_skipped_lead(&body, projects, plan.label_forms) {
                let (org, project, label) = key.value();
                failures.push(format!("sessions:{org}/{project}/{label}"));
            }
        }
    }
    if plan.dynamic_present {
        let table = txn.open_table(DYNAMIC_WORKERS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            if spawn_text_names_skipped_lead(&body, projects, plan.label_forms) {
                let (project_key, label) = key.value();
                failures.push(format!("dynamic_workers:{project_key}/{label}"));
            }
        }
    }
    if plan.crons_present && !plan.crons_unreadable {
        let table = txn.open_table(CRONS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            let residual = body.get("prompt").and_then(Value::as_str).is_some_and(|prompt| {
                rewrite_lead_references(prompt, projects, plan.label_forms) != prompt
            });
            if residual {
                failures.push(format!("crons:{}", key.value()));
            }
        }
    }
    if failures.is_empty() {
        return Ok(());
    }
    failures.sort();
    failures.dedup();
    Err(anyhow!(
        "the lead-forms migration could not reach its postcondition: {}",
        failures.join(", ")
    ))
}

fn spawn_text_names_skipped_lead(
    value: &Value,
    projects: &[ProjectIdentity],
    label_forms: bool,
) -> bool {
    ["charter", "kick", "resume_kick"].iter().any(|field| {
        value
            .get(*field)
            .and_then(Value::as_str)
            .is_some_and(|text| rewrite_lead_references(text, projects, label_forms) != text)
    })
}

/// Rewrite the seat-reference `lead` forms the first pass's guard skipped.
///
/// Three forms move: an address ending in `/lead` whose project segment
/// resolves against the configured projects (`Busytools/forge/lead`,
/// `busyblocks/lead`), a whole-token backticked `` `lead` `` label, and a
/// `lead` that follows the word `label` in an address. When `label_forms`
/// is false a stored thread is still labelled `lead`, `Lead` or `LEAD`,
/// so the bare and backticked forms are ambiguous and stay; the path form
/// still moves. A backticked identifier (`lead()`, `lead-in`) keeps its
/// word; a quoted old word in backticks is the accepted false-positive
/// risk.
///
/// The generic senses stay: the verb ("Lead with strength", "lead with
/// the deadline"), the typographic noun ("tech lead"), a path segment
/// that is not a configured project (`docs/lead`), a file name
/// (`forge/lead.rs`), a CSS class (`.lead`) and a code identifier
/// (`lead()`).
fn rewrite_lead_references(text: &str, projects: &[ProjectIdentity], label_forms: bool) -> String {
    let words = word_spans(text);
    if words.is_empty() {
        return text.to_owned();
    }
    let mut replacements: Vec<Option<String>> = vec![None; words.len()];
    for (index, (start, end)) in words.iter().enumerate() {
        let replacement = match &text[*start..*end] {
            "lead" => "orchestrator",
            "Lead" => "Orchestrator",
            "LEAD" => "ORCHESTRATOR",
            _ => continue,
        };
        if !is_skipped_lead_reference(text, &words, index, projects, label_forms) {
            continue;
        }
        replacements[index] = Some(replacement.to_owned());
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

/// Whether the word `lead` at `index` is one of the three seat-reference
/// forms the first pass skipped.
fn is_skipped_lead_reference(
    text: &str,
    words: &[(usize, usize)],
    index: usize,
    projects: &[ProjectIdentity],
    label_forms: bool,
) -> bool {
    let (start, end) = words[index];
    // A backticked token is the label being named; a backticked code
    // identifier (`lead()`, `lead-in`) is not the whole token and keeps
    // its word.
    if label_forms && text[..start].ends_with('`') && text[end..].starts_with('`') {
        return true;
    }
    // `label lead` or `label: lead`: a label value in an address. The
    // match is deliberately broad - any `label` followed, through
    // punctuation, by `lead` - and safe because every label form is
    // skipped while a stored thread still carries the old seat label, so
    // a `label lead` here can only name the project seat. The verb rule
    // read the word after it ("...) with the verdict") as the verb and
    // skipped the label.
    if label_forms && index > 0 {
        let (previous_start, previous_end) = words[index - 1];
        if text[previous_start..previous_end].eq_ignore_ascii_case("label")
            && text[previous_end..start].chars().all(|ch| {
                ch.is_whitespace() || matches!(ch, ':' | '=' | '`' | '"' | '\'' | '*' | '_')
            })
        {
            return true;
        }
    }
    // `.../<project>/lead` or `.../<org>/<project>/lead` in prose or a
    // path, when the address ends here and its project resolves.
    if text[..start].ends_with('/') && address_terminates(text, end) {
        return path_names_seat(&text[..start - 1], projects);
    }
    false
}

/// Whether the text after the word ends the address: a sentence period or
/// a closing bracket ends it, while a slash, a dash or a file extension
/// continues it.
fn address_terminates(text: &str, end: usize) -> bool {
    let mut rest = text[end..].chars();
    match rest.next() {
        None => true,
        Some('.') => !rest.next().is_some_and(|ch| ch.is_ascii_alphanumeric()),
        Some(ch) => !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-' && ch != '/',
    }
}

/// Whether the path prefix before a `/lead` names a seat. The address must
/// be exactly `<project>` or `<org>/<project>` for a configured identity.
/// Three guards keep a non-seat path out: the whitespace-delimited token
/// must not carry a URL scheme (a URL's punctuation can otherwise pass as
/// a boundary, `https://example.com/(Busytools/forge/lead)`), the address
/// must begin at a boundary rather than inside a word (`../...`,
/// `word.`), and the segment count rejects a deeper path
/// (`x/Busytools/forge/lead`). A segment that is no configured project
/// (`docs/lead`) is not a seat either. A scheme-less URL tail such as
/// `github.com/(busytools/forge/lead)` is the accepted residue: with no
/// scheme in the token nothing tells it from a seat address.
fn path_names_seat(prefix: &str, projects: &[ProjectIdentity]) -> bool {
    // The scheme check is scoped to the token the address sits in: a URL
    // earlier in the same field, in its own token, does not block a later
    // address. The step is byte-safe: `is_whitespace` matches multi-byte
    // characters (U+00A0, U+3000, ...).
    let token_start =
        prefix.rfind(char::is_whitespace).map_or(0, |index| index + ch_len(prefix, index));
    if prefix[token_start..].contains("://") {
        return false;
    }
    let address_start = prefix
        .rfind(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '/')))
        .map_or(0, |index| index + ch_len(prefix, index));
    // The address must begin at a boundary: a path glued into a word
    // (`x/...`, `../...`) is not one.
    if address_start > 0 {
        let boundary = prefix[..address_start].chars().next_back();
        let at_boundary = matches!(
            boundary,
            Some(ch) if ch.is_whitespace()
                || matches!(ch, '"' | '\'' | '`' | '(' | '[' | '{' | '<' | '*' | ',' | ';')
        );
        if !at_boundary {
            return false;
        }
    }
    let segments: Vec<&str> =
        prefix[address_start..].split('/').filter(|segment| !segment.is_empty()).collect();
    match segments.as_slice() {
        [project] => projects.iter().any(|identity| identity.name.eq_ignore_ascii_case(project)),
        [org, project] => projects.iter().any(|identity| {
            identity.name.eq_ignore_ascii_case(project) && identity.org.eq_ignore_ascii_case(org)
        }),
        _ => false,
    }
}

/// The byte length of the character at `index` (a `rfind` boundary).
fn ch_len(text: &str, index: usize) -> usize {
    text[index..].chars().next().map_or(0, char::len_utf8)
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
    task_chases: Vec<(String, Vec<u8>)>,
    crons: Vec<(String, Vec<u8>)>,
    gotify: Vec<([u8; 16], Vec<u8>)>,
    slack: Vec<([u8; 16], Vec<u8>)>,
    slack_threads: Vec<(String, String)>,
    slack_thread_deliveries: Vec<(String, String)>,
    slack_own_post_owners: Vec<(String, Vec<u8>)>,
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
    let mut task_chases = Vec::new();
    match txn.open_table(TASK_CHASES) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                task_chases.push((key.value().to_owned(), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("task_chases", &error);
            unreadable.insert("task_chases");
        }
    }
    let mut crons = Vec::new();
    match txn.open_table(CRONS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                crons.push((key.value().to_owned(), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("crons", &error);
            unreadable.insert("crons");
        }
    }
    let mut gotify = Vec::new();
    match txn.open_table(GOTIFY_SUBS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                gotify.push((key.value(), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("subscriptions", &error);
            unreadable.insert("subscriptions");
        }
    }
    let mut slack = Vec::new();
    match txn.open_table(SLACK_SUBS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                slack.push((key.value(), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("slack_subscriptions", &error);
            unreadable.insert("slack_subscriptions");
        }
    }
    let mut slack_threads = Vec::new();
    match txn.open_table(SLACK_THREADS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                slack_threads.push((key.value().to_owned(), value.value().to_owned()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("slack_threads", &error);
            unreadable.insert("slack_threads");
        }
    }
    let mut slack_thread_deliveries = Vec::new();
    match txn.open_table(SLACK_THREAD_DELIVERIES) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                slack_thread_deliveries.push((key.value().to_owned(), value.value().to_owned()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("slack_thread_deliveries", &error);
            unreadable.insert("slack_thread_deliveries");
        }
    }
    let mut slack_own_post_owners = Vec::new();
    match txn.open_table(SLACK_OWN_POST_OWNERS) {
        Ok(table) => {
            for entry in table.iter()? {
                let (key, value) = entry?;
                slack_own_post_owners.push((key.value().to_owned(), value.value().to_vec()));
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(error) => {
            warn_unreadable("slack_own_post_owners", &error);
            unreadable.insert("slack_own_post_owners");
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
        task_chases,
        crons,
        gotify,
        slack,
        slack_threads,
        slack_thread_deliveries,
        slack_own_post_owners,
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

/// The org a project name resolves to. `None` when the name is not
/// configured or more than one org claims it, so a name-keyed row cannot be
/// attributed to one seat.
fn resolve_org<'a>(projects: &'a [ProjectIdentity], name: &str) -> Option<&'a str> {
    let mut found = projects.iter().filter(|project| project.name == name);
    let first = found.next()?;
    found.next().is_none().then_some(first.org.as_str())
}

fn note_candidate(
    out: &mut BTreeSet<(Option<String>, String)>,
    projects: &[ProjectIdentity],
    org: Option<&str>,
    project: &str,
) {
    if project.is_empty() {
        return;
    }
    let org = org.map(str::to_owned).or_else(|| resolve_org(projects, project).map(str::to_owned));
    out.insert((org, project.to_owned()));
}

/// Every project a seat label can appear in, across every table that stores
/// one. The collision set is derived from this, not from `sessions` and
/// `dynamic_workers` alone: a thread the upgrade found already despawned has
/// no row in either, but its tasks, history, handoffs and reviews still name
/// it.
fn seat_candidates(
    snapshot: &Snapshot,
    projects: &[ProjectIdentity],
) -> BTreeSet<(Option<String>, String)> {
    let mut out = BTreeSet::new();
    for (_, bytes) in snapshot.tasks.iter().chain(&snapshot.task_archive) {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else { continue };
        if value.get("owner").and_then(|owner| owner.get("label")).and_then(Value::as_str)
            != Some(sessions::ORCHESTRATOR_LABEL)
        {
            continue;
        }
        let owner = value.get("owner");
        let org = owner.and_then(|owner| owner.get("org")).and_then(Value::as_str);
        let project = owner
            .and_then(|owner| owner.get("project"))
            .and_then(Value::as_str)
            .or_else(|| value.get("project_name").and_then(Value::as_str));
        if let Some(project) = project {
            note_candidate(&mut out, projects, org, project);
        }
    }
    for (_, bytes) in &snapshot.task_history {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else { continue };
        let seat = value.get("by").and_then(|by| by.get("seat"));
        if seat.and_then(|seat| seat.get("label")).and_then(Value::as_str)
            != Some(sessions::ORCHESTRATOR_LABEL)
        {
            continue;
        }
        let org = seat.and_then(|seat| seat.get("org")).and_then(Value::as_str);
        let project = seat.and_then(|seat| seat.get("project")).and_then(Value::as_str);
        if let Some(project) = project {
            note_candidate(&mut out, projects, org, project);
        }
    }
    for (key, _) in &snapshot.handoffs {
        let parts: Vec<&str> = key.split('\u{0}').collect();
        if parts.len() >= 3 && parts[2] == sessions::ORCHESTRATOR_LABEL {
            note_candidate(&mut out, projects, Some(parts[0]), parts[1]);
        }
    }
    for (key, bytes) in snapshot.review_threads.iter().chain(&snapshot.reviews) {
        if review_names_seat(bytes, sessions::ORCHESTRATOR_LABEL) {
            note_candidate(&mut out, projects, None, &key.0);
        }
    }
    for (key, bytes) in &snapshot.task_chases {
        let key_subject = chase_subject(key);
        let value_subject = serde_json::from_slice::<Value>(bytes)
            .ok()
            .and_then(|value| value.get("subject").and_then(Value::as_str).map(str::to_owned));
        let names = key_subject == Some(sessions::ORCHESTRATOR_LABEL)
            || value_subject.as_deref() == Some(sessions::ORCHESTRATOR_LABEL);
        if !names {
            continue;
        }
        let project = key.split('\u{0}').next().unwrap_or_default();
        note_candidate(&mut out, projects, None, project);
    }
    for (_, bytes) in &snapshot.crons {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else { continue };
        if value.get("team_role").and_then(Value::as_str) == Some(sessions::ORCHESTRATOR_LABEL)
            && let Some(project) = value.get("project_name").and_then(Value::as_str)
        {
            note_candidate(&mut out, projects, None, project);
        }
    }
    for (_, bytes) in snapshot.gotify.iter().chain(&snapshot.slack) {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else { continue };
        if value.get("team_role").and_then(Value::as_str) == Some(sessions::ORCHESTRATOR_LABEL)
            && let Some(project) = value.get("project").and_then(Value::as_str)
        {
            note_candidate(&mut out, projects, None, project);
        }
    }
    for (_, text) in &snapshot.slack_threads {
        let Ok(value) = serde_json::from_str::<Value>(text) else { continue };
        for owner in slack_thread_owners(&value) {
            if owner.get("team_role").and_then(Value::as_str) == Some(sessions::ORCHESTRATOR_LABEL)
                && let Some(project) = owner.get("project").and_then(Value::as_str)
            {
                note_candidate(&mut out, projects, None, project);
            }
        }
    }
    for (_, bytes) in &snapshot.slack_own_post_owners {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else { continue };
        if value.get("team_role").and_then(Value::as_str) == Some(sessions::ORCHESTRATOR_LABEL)
            && let Some(project) = value.get("project").and_then(Value::as_str)
        {
            note_candidate(&mut out, projects, None, project);
        }
    }
    // A delivery row carries its owner in the key rather than a body: the
    // last segment is `1<role>` for a thread destination.
    for (key, _) in &snapshot.slack_thread_deliveries {
        let parts: Vec<&str> = key.split('\u{0}').collect();
        if parts.len() == 5 && parts[4].strip_prefix('1') == Some(sessions::ORCHESTRATOR_LABEL) {
            note_candidate(&mut out, projects, None, parts[3]);
        }
    }
    out
}

/// The subject field a chase key carries: `project\0task\0subject\0rung\0nanos`.
fn chase_subject(key: &str) -> Option<&str> {
    let mut parts = key.split('\u{0}');
    (parts.next(), parts.next(), parts.next()).2.filter(|subject| !subject.is_empty())
}

/// The owner objects of a followed Slack thread - its anchored owners and
/// the sessions that joined it by posting.
fn slack_thread_owners(value: &Value) -> Vec<&Value> {
    let mut owners = Vec::new();
    for field in ["owners", "participants"] {
        if let Some(items) = value.get(field).and_then(Value::as_array) {
            owners.extend(items);
        }
    }
    owners
}

/// Whether any review author inside a stored blob names `label`.
fn review_names_seat(bytes: &[u8], label: &str) -> bool {
    fn walk(value: &Value, label: &str) -> bool {
        match value {
            Value::Array(items) => items.iter().any(|item| walk(item, label)),
            Value::Object(map) => {
                let author = map
                    .get("author")
                    .and_then(|author| author.get("Agent"))
                    .and_then(|agent| agent.get("label"))
                    .and_then(Value::as_str);
                author == Some(label) || map.values().any(|child| walk(child, label))
            }
            _ => false,
        }
    }
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else { return false };
    walk(&value, label)
}

/// One row the plan read: its old key, its new key, and the bytes to store
/// under it. `changed` is false for a row that only needed reading - a
/// session row keeps its place in the plan so the collision checks see every
/// key, and apply writes only the changed ones.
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
    task_chases: Vec<Change<String>>,
    crons: Vec<Change<String>>,
    gotify: Vec<Change<[u8; 16]>>,
    slack: Vec<Change<[u8; 16]>>,
    slack_threads: Vec<Change<String>>,
    slack_thread_deliveries: Vec<Change<String>>,
    slack_own_post_owners: Vec<Change<String>>,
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
    // A candidate whose project identity cannot be resolved is keyed by
    // project name alone; it still needs a label, and rename logging still
    // needs somewhere to record it.
    let mut orphan_by_name: BTreeMap<String, String> = BTreeMap::new();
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
        if let Some(identity) = identity_for_key(project_key) {
            legacy_by_project
                .insert((identity.org.clone(), identity.name.clone()), new_label.clone());
        } else {
            orphan_by_name.insert(project_key.clone(), new_label.clone());
        }
        renamed.push(SeatRename {
            table: "dynamic_workers",
            project: Some(project_key.clone()),
            old_label: label.clone(),
            new_label,
        });
    }

    // The collision set is every table a seat label can live in, not only
    // the two that carry a live thread. A thread labelled `orchestrator`
    // whose own row was gone before the upgrade still owns tasks, history,
    // handoffs and reviews; without a legacy label of its own those rows
    // would silently become the project seat's. Each such project gets the
    // next number, in project order so the naming is deterministic.
    for (org, project) in seat_candidates(snapshot, projects) {
        if let Some(org) = &org
            && legacy_by_project.contains_key(&(org.clone(), project.clone()))
        {
            continue;
        }
        // A name-only row whose project already has a renamed seat under
        // some org needs no third label: it resolves through the name map,
        // which answers ambiguous if the name spans more than one seat.
        if org.is_none() && legacy_by_project.keys().any(|(_, name)| name == &project) {
            continue;
        }
        counter += 1;
        let new_label = format!("{LEGACY_PREFIX}{counter}");
        match org {
            Some(org) => {
                legacy_by_project.insert((org, project.clone()), new_label.clone());
            }
            None => {
                orphan_by_name.insert(project.clone(), new_label.clone());
            }
        }
        renamed.push(SeatRename {
            table: "seat_rows",
            project: Some(project),
            old_label: sessions::ORCHESTRATOR_LABEL.to_owned(),
            new_label,
        });
    }

    let mut legacy_by_name: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut note_name = |name: &str, label: &str| match legacy_by_name.entry(name.to_owned()) {
        std::collections::btree_map::Entry::Vacant(slot) => {
            slot.insert(Some(label.to_owned()));
        }
        std::collections::btree_map::Entry::Occupied(mut slot) => {
            if slot.get().as_deref() != Some(label) {
                slot.insert(None);
            }
        }
    };
    for ((_, name), label) in &legacy_by_project {
        note_name(name, label);
    }
    for (name, label) in &orphan_by_name {
        note_name(name, label);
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
        task_chases: Vec::new(),
        crons: Vec::new(),
        gotify: Vec::new(),
        slack: Vec::new(),
        slack_threads: Vec::new(),
        slack_thread_deliveries: Vec::new(),
        slack_own_post_owners: Vec::new(),
        legacy_by_project,
        legacy_by_name,
        seat_projects: BTreeSet::new(),
        renamed,
        skipped: 0,
        unreadable: snapshot.unreadable.clone(),
    };

    for ((org, project, label), bytes) in &snapshot.sessions {
        let mut value = match serde_json::from_slice::<Value>(bytes) {
            Ok(value) => value,
            Err(error) => {
                // A corrupt row that already sits on the label the project
                // seat is about to take is re-keyed to the legacy name its
                // pre-scan assigned: leaving it would let the seat's insert
                // silently overwrite its bytes. It stays undecodable and so
                // exempt from the postcondition, but nothing is lost.
                if label == sessions::ORCHESTRATOR_LABEL
                    && let Some(new_label) =
                        plan.legacy_by_project.get(&(org.clone(), project.clone()))
                    && *new_label != *label
                {
                    tracing::warn!(
                        target: "forge_workspace::store::reserved_label",
                        event_name = "reserved_label_corrupt_row_rekeyed",
                        table = "sessions",
                        key = %format!("{org}/{project}/{label}"),
                        %error,
                        new = %new_label,
                        "an undecodable session row on the project seat's future key was moved \
                         to its legacy label to preserve it",
                    );
                    plan.skipped += 1;
                    plan.sessions.push(Change {
                        old_key: (org.clone(), project.clone(), label.clone()),
                        new_key: (org.clone(), project.clone(), new_label.clone()),
                        value: bytes.clone(),
                        changed: true,
                    });
                    continue;
                }
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "sessions",
                    key = %format!("{org}/{project}/{label}"),
                    %error,
                    "skipping a session row that failed to decode",
                );
                plan.skipped += 1;
                continue;
            }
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
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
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
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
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
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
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
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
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
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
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
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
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

    for (key, bytes) in &snapshot.task_chases {
        match rewrite_chase_row(key, bytes, &plan) {
            Ok(Some(change)) => plan.task_chases.push(change),
            Ok(None) => {}
            Err(error) => {
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "task_chases",
                    key = %key,
                    %error,
                    "skipping a chase row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, bytes) in &snapshot.crons {
        match rewrite_team_role_row(key, bytes, &plan, "project_name", "crons") {
            Ok(Some(change)) => plan.crons.push(change),
            Ok(None) => {}
            Err(error) => {
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "crons",
                    key = %key,
                    %error,
                    "skipping a cron row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, bytes) in &snapshot.gotify {
        match rewrite_team_role_bytes(key, bytes, &plan, "project", "subscriptions") {
            Ok(Some(change)) => plan.gotify.push(change),
            Ok(None) => {}
            Err(error) => {
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "subscriptions",
                    key = %uuid::Uuid::from_bytes(*key),
                    %error,
                    "skipping a Gotify subscription row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, bytes) in &snapshot.slack {
        match rewrite_team_role_bytes(key, bytes, &plan, "project", "slack_subscriptions") {
            Ok(Some(change)) => plan.slack.push(change),
            Ok(None) => {}
            Err(error) => {
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "slack_subscriptions",
                    key = %uuid::Uuid::from_bytes(*key),
                    %error,
                    "skipping a Slack subscription row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, text) in &snapshot.slack_threads {
        match rewrite_slack_thread_row(key, text, &plan) {
            Ok(Some(change)) => plan.slack_threads.push(change),
            Ok(None) => {}
            Err(error) => {
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "slack_threads",
                    key = %key,
                    %error,
                    "skipping a Slack thread row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, value) in &snapshot.slack_thread_deliveries {
        match rewrite_delivery_row(key, value, &plan) {
            Ok(Some(change)) => plan.slack_thread_deliveries.push(change),
            Ok(None) => {}
            Err(error) => {
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "slack_thread_deliveries",
                    key = %key,
                    %error,
                    "skipping a Slack delivery row that failed to rewrite",
                );
                plan.skipped += 1;
            }
        }
    }
    for (key, bytes) in &snapshot.slack_own_post_owners {
        match rewrite_team_role_row(key, bytes, &plan, "project", "slack_own_post_owners") {
            Ok(Some(change)) => plan.slack_own_post_owners.push(change),
            Ok(None) => {}
            Err(error) => {
                if error.downcast_ref::<UnmappableSeat>().is_some() {
                    return Err(error);
                }
                tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    table = "slack_own_post_owners",
                    key = %key,
                    %error,
                    "skipping a Slack own-post owner row that failed to decode",
                );
                plan.skipped += 1;
            }
        }
    }

    check_collisions(&plan, projects)?;
    Ok(plan)
}

/// Rewrite a chase row's subject and re-key it under the new subject.
fn rewrite_chase_row(
    key: &str,
    bytes: &[u8],
    plan: &Plan,
) -> anyhow::Result<Option<Change<String>>> {
    let mut value = serde_json::from_slice::<Value>(bytes)?;
    let parts: Vec<&str> = key.split('\u{0}').collect();
    let project = value
        .get("project_name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| parts.first().map(|project| (*project).to_owned()))
        .unwrap_or_default();
    let where_ = format!("task_chases:{key}");
    let mut changed = false;
    if let Some(subject) = value.get("subject").and_then(Value::as_str).map(str::to_owned) {
        let new_subject = renamed_label(plan, &subject, None, &project, &where_)?;
        if new_subject != subject {
            set_string(&mut value, &["subject"], &new_subject);
            changed = true;
        }
    }
    let mut new_key = key.to_owned();
    if parts.len() == 5 {
        let key_subject = parts[2];
        let new_subject = renamed_label(plan, key_subject, None, &project, &where_)?;
        if new_subject != key_subject {
            let mut rebuilt = parts.clone();
            rebuilt[2] = new_subject.as_str();
            new_key = rebuilt.join("\u{0}");
            changed = true;
        }
    }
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

/// Rewrite `team_role` on a JSON-object row keyed by a string.
fn rewrite_team_role_row(
    key: &str,
    bytes: &[u8],
    plan: &Plan,
    project_field: &str,
    table: &str,
) -> anyhow::Result<Option<Change<String>>> {
    let mut value = serde_json::from_slice::<Value>(bytes)?;
    if !rewrite_team_role(&mut value, plan, project_field, &format!("{table}:{key}"))? {
        return Ok(None);
    }
    Ok(Some(Change {
        old_key: key.to_owned(),
        new_key: key.to_owned(),
        value: serde_json::to_vec(&value)?,
        changed: true,
    }))
}

/// Rewrite `team_role` on a JSON-object row keyed by a uuid.
fn rewrite_team_role_bytes(
    key: &[u8; 16],
    bytes: &[u8],
    plan: &Plan,
    project_field: &str,
    table: &str,
) -> anyhow::Result<Option<Change<[u8; 16]>>> {
    let mut value = serde_json::from_slice::<Value>(bytes)?;
    if !rewrite_team_role(
        &mut value,
        plan,
        project_field,
        &format!("{table}:{}", uuid::Uuid::from_bytes(*key)),
    )? {
        return Ok(None);
    }
    Ok(Some(Change {
        old_key: *key,
        new_key: *key,
        value: serde_json::to_vec(&value)?,
        changed: true,
    }))
}

fn rewrite_team_role(
    value: &mut Value,
    plan: &Plan,
    project_field: &str,
    where_: &str,
) -> anyhow::Result<bool> {
    let Some(role) = value.get("team_role").and_then(Value::as_str).map(str::to_owned) else {
        return Ok(false);
    };
    // `None` is the project seat; only the legacy thread label moves. A
    // stored `lead` cannot occur (it was the reserved seat label before the
    // cut), so it is left alone rather than rerouted to the seat.
    if role != sessions::ORCHESTRATOR_LABEL {
        return Ok(false);
    }
    let project = value.get(project_field).and_then(Value::as_str).unwrap_or_default();
    let new_role = renamed_label(plan, &role, None, project, where_)?;
    if new_role == role {
        return Ok(false);
    }
    set_string(value, &["team_role"], &new_role);
    Ok(true)
}

/// Re-key one Slack delivery high-water row whose destination is a thread.
///
/// The key is `workspace, conversation, parent_ts, project, 1<role>`; the
/// role segment is re-keyed with the thread it names, so the destination
/// keeps its place instead of starting from no delivery on the first sweep
/// after the upgrade, which would hand it the whole overlap window again.
fn rewrite_delivery_row(
    key: &str,
    value: &str,
    plan: &Plan,
) -> anyhow::Result<Option<Change<String>>> {
    let parts: Vec<&str> = key.split('\u{0}').collect();
    if parts.len() != 5 {
        return Ok(None);
    }
    let Some(role) = parts[4].strip_prefix('1') else {
        return Ok(None);
    };
    if role != sessions::ORCHESTRATOR_LABEL {
        return Ok(None);
    }
    let project = parts[3];
    let new_role =
        renamed_label(plan, role, None, project, &format!("slack_thread_deliveries:{key}"))?;
    if new_role == role {
        return Ok(None);
    }
    let new_key = format!(
        "{}\u{0}{}\u{0}{}\u{0}{}\u{0}1{}",
        parts[0], parts[1], parts[2], parts[3], new_role
    );
    Ok(Some(Change {
        old_key: key.to_owned(),
        new_key,
        value: value.as_bytes().to_vec(),
        changed: true,
    }))
}

/// Rewrite the `team_role` of every owner and participant on a followed
/// Slack thread.
fn rewrite_slack_thread_row(
    key: &str,
    text: &str,
    plan: &Plan,
) -> anyhow::Result<Option<Change<String>>> {
    let mut value = serde_json::from_str::<Value>(text)?;
    let mut changed = false;
    for field in ["owners", "participants"] {
        if let Some(items) = value.get_mut(field).and_then(Value::as_array_mut) {
            for owner in items {
                changed |=
                    rewrite_team_role(owner, plan, "project", &format!("slack_threads:{key}"))?;
            }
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

/// A collision is a label that, after the renames, two rows would share.
/// It is reported rather than resolved: picking one of two seats is the
/// user's call, and a guess would attach one thread's history to another.
///
/// The dynamic rows are compared against the session rows as well as among
/// themselves because the pre-retirement boot sweep
/// (`sessions::migrate_from_dynamic_workers`, deleted with the table)
/// moved every dynamic row it could key onto `sessions` by label: a
/// renamed row landing on a session key could have overwritten a pre-cut
/// thread that already held the minted legacy label. That sweep is gone,
/// and this build deletes every dynamic row after this pass runs, so the
/// clobber can no longer happen. The comparison is kept as a frozen
/// conservative refusal of the first pass: removing it would turn a
/// pre-rename store's refused boot into a successful one, and that
/// behaviour change is its own decision. A store that trips it refuses
/// every boot until the collision is resolved by hand or the store is
/// replaced. A dynamic row whose label did not change was the sweep's
/// documented merge onto its own session row, not a collision.
fn check_collisions(plan: &Plan, projects: &[ProjectIdentity]) -> anyhow::Result<()> {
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
    // A session row renamed to the same legacy label is the paired row for
    // the same seat (the pre-scan numbers the pair together), and the
    // retired sweep merged the pair back onto it by design. Only a row that
    // already carried the minted label before this migration is a thread
    // the rename would have overwritten.
    let preexisting_session_keys: BTreeSet<(String, String, String)> = plan
        .sessions
        .iter()
        .filter(|change| change.old_key.2 != sessions::ORCHESTRATOR_LABEL)
        .map(|change| change.new_key.clone())
        .collect();
    for change in
        plan.dynamic.iter().filter(|change| change.old_key.1 == sessions::ORCHESTRATOR_LABEL)
    {
        let Some(identity) = projects.iter().find(|project| project.key == change.new_key.0) else {
            // The old sweep could not key this row by `(org, project,
            // label)`, so it stayed in the retired table; this build drops
            // it with the table after this pass runs.
            continue;
        };
        let key = (identity.org.clone(), identity.name.clone(), change.new_key.1.clone());
        if !preexisting_session_keys.contains(&key) {
            continue;
        }
        return Err(anyhow!(
            "orchestrator label collision: {} (rows: dynamic_workers:{}/{}, sessions:{}/{}/{})",
            change.new_key.1,
            change.old_key.0,
            change.old_key.1,
            key.0,
            key.1,
            key.2,
        ));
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
        for (definition, changes) in [
            (CRONS, &plan.crons),
            (SLACK_OWN_POST_OWNERS, &plan.slack_own_post_owners),
            (TASK_CHASES, &plan.task_chases),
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
        for (definition, changes) in [(GOTIFY_SUBS, &plan.gotify), (SLACK_SUBS, &plan.slack)] {
            if changes.is_empty() {
                continue;
            }
            let mut table = txn.open_table(definition)?;
            for change in changes {
                if change.changed {
                    table.insert(change.new_key, change.value.as_slice())?;
                }
            }
        }
        if !plan.slack_threads.is_empty() {
            let mut table = txn.open_table(SLACK_THREADS)?;
            for change in &plan.slack_threads {
                if !change.changed {
                    continue;
                }
                let text = std::str::from_utf8(&change.value)
                    .context("re-encode the migrated Slack thread record")?;
                table.insert(change.new_key.as_str(), text)?;
            }
        }
        if !plan.slack_thread_deliveries.is_empty() {
            let mut table = txn.open_table(SLACK_THREAD_DELIVERIES)?;
            for change in &plan.slack_thread_deliveries {
                if change.changed && change.old_key != change.new_key {
                    table.remove(change.old_key.as_str())?;
                }
            }
            for change in &plan.slack_thread_deliveries {
                if !change.changed {
                    continue;
                }
                let value = std::str::from_utf8(&change.value)
                    .context("re-encode the migrated Slack delivery record")?;
                table.insert(change.new_key.as_str(), value)?;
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
            .chain(&plan.task_chases)
            .chain(&plan.crons)
            .chain(&plan.slack_thread_deliveries)
            .chain(&plan.slack_own_post_owners)
            .filter(|change| change.changed)
            .count()
            + plan.review_threads.iter().filter(|change| change.changed).count()
            + plan.reviews.iter().filter(|change| change.changed).count()
            + plan.gotify.iter().filter(|change| change.changed).count()
            + plan.slack.iter().filter(|change| change.changed).count()
            + plan.slack_threads.iter().filter(|change| change.changed).count(),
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

/// Every rewritten value the plan will write, for a postcondition that asks
/// whether a label landed somewhere.
fn planned_values(plan: &Plan) -> Vec<&[u8]> {
    let mut values = Vec::new();
    for change in &plan.tasks {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.task_archive {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.task_history {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.handoffs {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.review_threads {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.reviews {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.task_chases {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.crons {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.gotify {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.slack {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.slack_threads {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    for change in &plan.slack_own_post_owners {
        if change.changed {
            values.push(change.value.as_slice());
        }
    }
    values
}

/// The postcondition, read back inside the same transaction: no non-skipped
/// row still names the old seat, each project that stored a seat row holds
/// exactly one of them, and every announced legacy rename is on the store.
fn check_postcondition(txn: &redb::WriteTransaction, plan: &Plan) -> anyhow::Result<()> {
    let mut failures: Vec<String> = Vec::new();

    // Every legacy re-key the pre-scan announced must be on the store, and
    // every project that only ever named the thread in tasks or history must
    // see its legacy label land somewhere. A rename that was planned but not
    // written is the F2 failure: the row would stay on the project seat.
    {
        let table = txn.open_table(SESSIONS)?;
        for change in plan
            .sessions
            .iter()
            .filter(|change| change.changed && change.old_key.2 == sessions::ORCHESTRATOR_LABEL)
        {
            let present = table
                .get((
                    change.new_key.0.as_str(),
                    change.new_key.1.as_str(),
                    change.new_key.2.as_str(),
                ))?
                .is_some();
            if !present {
                failures.push(format!(
                    "sessions:{}/{}/{} did not re-key",
                    change.old_key.0, change.old_key.1, change.old_key.2
                ));
            }
        }
    }
    {
        let table = txn.open_table(DYNAMIC_WORKERS)?;
        for change in plan
            .dynamic
            .iter()
            .filter(|change| change.changed && change.old_key.1 == sessions::ORCHESTRATOR_LABEL)
        {
            let present =
                table.get((change.new_key.0.as_str(), change.new_key.1.as_str()))?.is_some();
            if !present {
                failures.push(format!(
                    "dynamic_workers:{}/{} did not re-key",
                    change.old_key.0, change.old_key.1
                ));
            }
        }
    }
    if !plan.unreadable.contains("slack_thread_deliveries") {
        // A delivery high-water row re-keyed by the plan must be on the
        // store under its new key: left behind, the first sweep after the
        // upgrade re-hands the overlap window to the renamed thread.
        let table = txn.open_table(SLACK_THREAD_DELIVERIES)?;
        for change in plan.slack_thread_deliveries.iter().filter(|change| change.changed) {
            if table.get(change.new_key.as_str())?.is_none() {
                failures.push(format!("slack_thread_deliveries:{} did not re-key", change.old_key));
            }
        }
    }
    let planned_values = planned_values(plan);
    // A delivery-only thread's minted label exists nowhere in a rewritten
    // record value: the re-keyed delivery key is the only row that names it.
    let planned_delivery_keys: Vec<&[u8]> = plan
        .slack_thread_deliveries
        .iter()
        .filter(|change| change.changed)
        .map(|change| change.new_key.as_bytes())
        .collect();
    for rename in plan.renamed.iter().filter(|rename| rename.table == "seat_rows") {
        let mentions = planned_values.iter().chain(planned_delivery_keys.iter()).any(|value| {
            value
                .windows(rename.new_label.len())
                .any(|window| window == rename.new_label.as_bytes())
        });
        if !mentions {
            failures.push(format!(
                "legacy label {} was planned for a table-only thread but no row names it",
                rename.new_label
            ));
        }
    }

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

    // The durable families, read back as a fact about the store: a cron,
    // Gotify or Slack row whose `team_role` still names the project seat
    // would fire onto the orchestrator, deliver into its chat, or never be
    // removed by the renamed thread's own teardown. The chase subject is
    // the same statement for the ledger, in both its key and its body.
    if !plan.unreadable.contains("crons") {
        let table = txn.open_table(CRONS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            if body.get("team_role").and_then(Value::as_str) == Some(sessions::ORCHESTRATOR_LABEL) {
                failures.push(format!("crons:{}", key.value()));
            }
        }
    }
    if !plan.unreadable.contains("subscriptions") {
        let table = txn.open_table(GOTIFY_SUBS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            if body.get("team_role").and_then(Value::as_str) == Some(sessions::ORCHESTRATOR_LABEL) {
                failures.push(format!("subscriptions:{}", uuid::Uuid::from_bytes(key.value())));
            }
        }
    }
    if !plan.unreadable.contains("slack_subscriptions") {
        let table = txn.open_table(SLACK_SUBS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            if body.get("team_role").and_then(Value::as_str) == Some(sessions::ORCHESTRATOR_LABEL) {
                failures
                    .push(format!("slack_subscriptions:{}", uuid::Uuid::from_bytes(key.value())));
            }
        }
    }
    if !plan.unreadable.contains("slack_threads") {
        let table = txn.open_table(SLACK_THREADS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_str::<Value>(value.value()) else {
                continue;
            };
            let residual = slack_thread_owners(&body).iter().any(|owner| {
                owner.get("team_role").and_then(Value::as_str) == Some(sessions::ORCHESTRATOR_LABEL)
            });
            if residual {
                failures.push(format!("slack_threads:{}", key.value()));
            }
        }
    }
    if !plan.unreadable.contains("slack_own_post_owners") {
        let table = txn.open_table(SLACK_OWN_POST_OWNERS)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let Ok(body) = serde_json::from_slice::<Value>(value.value()) else {
                continue;
            };
            if body.get("team_role").and_then(Value::as_str) == Some(sessions::ORCHESTRATOR_LABEL) {
                failures.push(format!("slack_own_post_owners:{}", key.value()));
            }
        }
    }
    if !plan.unreadable.contains("task_chases") {
        let table = txn.open_table(TASK_CHASES)?;
        for entry in table.iter()? {
            let (key, value) = entry?;
            let key_subject = chase_subject(key.value());
            let body_subject = serde_json::from_slice::<Value>(value.value())
                .ok()
                .and_then(|body| body.get("subject").and_then(Value::as_str).map(str::to_owned));
            if key_subject == Some(sessions::ORCHESTRATOR_LABEL)
                || body_subject.as_deref() == Some(sessions::ORCHESTRATOR_LABEL)
            {
                failures.push(format!("task_chases:{}", key.value()));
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
        if let Some(label) = owner.get("label").and_then(Value::as_str).map(str::to_owned) {
            let new_label = renamed_label(
                plan,
                &label,
                Some(&(org, project)),
                &project_name,
                &format!("tasks:{key}"),
            )?;
            if new_label != label {
                owner.insert("label".to_owned(), Value::String(new_label));
                changed = true;
            }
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
        if let Some(label) = seat.get("label").and_then(Value::as_str).map(str::to_owned) {
            let new_label = renamed_label(
                plan,
                &label,
                Some(&(org, project.clone())),
                &project,
                &format!("task_history:{key}"),
            )?;
            if new_label != label {
                seat.insert("label".to_owned(), Value::String(new_label));
                changed = true;
            }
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
    let renamed = renamed_label(
        plan,
        label,
        Some(&(org.to_owned(), project.to_owned())),
        project,
        &format!("handoffs:{key}"),
    )?;
    if renamed != label {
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
    if !rewrite_review_authors(&mut value, plan, &key.0)? {
        return Ok(None);
    }
    Ok(Some(Change {
        old_key: key.clone(),
        new_key: key.clone(),
        value: serde_json::to_vec(&value)?,
        changed: true,
    }))
}

fn rewrite_review_authors(value: &mut Value, plan: &Plan, project: &str) -> anyhow::Result<bool> {
    let mut changed = false;
    match value {
        Value::Array(items) => {
            for item in items {
                changed |= rewrite_review_authors(item, plan, project)?;
            }
        }
        Value::Object(map) => {
            if let Some(label) = map
                .get("author")
                .and_then(|author| author.get("Agent"))
                .and_then(|agent| agent.get("label"))
                .and_then(Value::as_str)
                .map(str::to_owned)
            {
                let new_label =
                    renamed_label(plan, &label, None, project, &format!("reviews:{project}"))?;
                if new_label != label {
                    if let Some(agent) = map
                        .get_mut("author")
                        .and_then(Value::as_object_mut)
                        .and_then(|author| author.get_mut("Agent"))
                        .and_then(Value::as_object_mut)
                    {
                        agent.insert("label".to_owned(), Value::String(new_label));
                    }
                    changed = true;
                }
            }
            for (_, child) in map.iter_mut() {
                changed |= rewrite_review_authors(child, plan, project)?;
            }
        }
        _ => {}
    }
    Ok(changed)
}

/// The new spelling of a stored seat label: the old project-seat label
/// becomes `orchestrator`, and a thread that already used `orchestrator`
/// becomes its legacy name for the project.
///
/// A row that still says `orchestrator` and cannot be mapped is an error,
/// never left as it is: after the rewrite that literal is the project seat,
/// so leaving it would hand a dead thread's history to the orchestrator.
fn renamed_label(
    plan: &Plan,
    label: &str,
    project_key: Option<&(String, String)>,
    project_name: &str,
    where_: &str,
) -> anyhow::Result<String> {
    if label == OLD_SEAT_LABEL {
        return Ok(sessions::ORCHESTRATOR_LABEL.to_owned());
    }
    if label != sessions::ORCHESTRATOR_LABEL {
        return Ok(label.to_owned());
    }
    if let Some(key) = project_key
        && let Some(new_label) = plan.legacy_by_project.get(key)
    {
        return Ok(new_label.clone());
    }
    match plan.legacy_by_name.get(project_name) {
        Some(Some(new_label)) => Ok(new_label.clone()),
        Some(None) => Err(UnmappableSeat(format!(
            "orchestrator label collision: project `{project_name}` is claimed by seats with \
             different legacy labels, so {where_} cannot be attributed"
        ))
        .into()),
        None => Err(UnmappableSeat(format!(
            "orchestrator label collision: {where_} names `orchestrator` in project \
             `{project_name}`, but no renamed thread was found for it"
        ))
        .into()),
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
///
/// The generic senses are left alone. For `lead` those are the verb and
/// typographic senses - `led`, `leading`, `lead(s) to`, `lead(s) with`
/// ("lead with the recommendation"), and `lead-in`. For `worker` they are
/// the qualified senses - a web, service, pdf.js, Rust, OS, Go or
/// Cloudflare worker, and background work - which name a platform's or
/// runtime's worker, not a forge seat.
fn rewrite_seat_text(text: &str) -> String {
    let words: Vec<(usize, usize)> = word_spans(text);
    if words.is_empty() {
        return text.to_owned();
    }
    let mut replacements: Vec<Option<String>> = vec![None; words.len()];
    for (index, (start, end)) in words.iter().enumerate() {
        // A word that is part of a path, an identifier or a version is not
        // the seat word. `forge_sdk_worker.rs` and `store/reserved_label.rs`
        // are kept verbatim; a sentence-ending period is not.
        if is_identifier_token(text, *start, *end) {
            continue;
        }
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
                // `this` and `that` introduce the word as determiners only
                // in front of the base form; in front of `leads` they are
                // the subject of the verb ("this leads into the next
                // phase").
                let plural_verb = lower == "leads";
                let article_before =
                    previous.map(str::to_ascii_lowercase).is_some_and(|word| match word.as_str() {
                        "the" | "a" | "an" | "these" | "those" | "his" | "her" | "its"
                        | "their" | "our" | "my" | "your" => true,
                        "this" | "that" => !plural_verb,
                        _ => false,
                    });
                // The prepositional verb senses: "leads to", "lead with",
                // "leads into the next phase", through, toward, by. An
                // article or possessive before the word makes it the seat
                // noun instead: "the lead through the migration" moves,
                // while "the path leads through the mountains" and "Lead
                // through the change" keep.
                if !article_before
                    && matches!(
                        next_lower.as_deref(),
                        Some("to" | "with" | "into" | "through" | "toward" | "towards" | "by")
                    )
                {
                    continue;
                }
                // `in` after an article or possessive is the seat noun and
                // moves; introduced by nothing it is the imperative or a
                // subject's verb ("Lead in a way that builds trust"), and a
                // hyphen between the two words makes the `lead-in` compound.
                // Only the noun case falls through.
                if next_lower.as_deref() == Some("in") {
                    // The compound's own hyphen sits flush against both
                    // words; a spaced dash between them is punctuation
                    // around the seat noun, not a lead-in.
                    let compound = words
                        .get(index + 1)
                        .is_some_and(|(next_start, _)| &text[*end..*next_start] == "-");
                    if compound || !article_before {
                        continue;
                    }
                }
                // A transitive verb takes an object: an imperative "Lead the
                // port batch" at a sentence start, or a subject pronoun's
                // "this leads the team". A seat noun follows its own article
                // or another noun, never a sentence start or a subject
                // pronoun, so the two signals together keep the verb.
                let object_follows = matches!(
                    next_lower.as_deref(),
                    Some(
                        "the"
                            | "a"
                            | "an"
                            | "this"
                            | "that"
                            | "these"
                            | "those"
                            | "his"
                            | "her"
                            | "its"
                            | "their"
                            | "our"
                            | "my"
                            | "your"
                    )
                );
                let verb_subject = previous.is_none()
                    || matches!(
                        previous.map(str::to_ascii_lowercase).as_deref(),
                        Some(
                            "you"
                                | "we"
                                | "they"
                                | "i"
                                | "who"
                                | "this"
                                | "it"
                                | "that"
                                | "to"
                                | "never"
                                | "always"
                                | "must"
                                | "will"
                                | "can"
                                | "should"
                                | "would"
                                | "may"
                                | "not"
                        )
                    );
                if object_follows && verb_subject {
                    continue;
                }
                let plural = lower == "leads";
                let replacement = if plural { "orchestrators" } else { "orchestrator" };
                let replacement = match word {
                    "Lead" | "Leads" => capitalise(replacement),
                    "LEAD" | "LEADS" => replacement.to_ascii_uppercase(),
                    _ => replacement.to_owned(),
                };
                replacements[index] = Some(replacement);
            }
            "worker" | "workers" => {
                if previous.is_some_and(|word| {
                    matches!(
                        word.to_ascii_lowercase().as_str(),
                        "web"
                            | "service"
                            | "pdf"
                            | "js"
                            | "rust"
                            | "os"
                            | "go"
                            | "cloudflare"
                            | "background"
                    )
                }) {
                    continue;
                }
                // "Go concurrency worker pools" carries its qualifier two
                // words back: the middle word is the generic noun the pool
                // belongs to, not a forge seat.
                let two_back = index.checked_sub(2).map(|index| {
                    let (start, end) = words[index];
                    text[start..end].to_ascii_lowercase()
                });
                if previous.is_some_and(|word| word.eq_ignore_ascii_case("concurrency"))
                    && two_back.as_deref() == Some("go")
                {
                    continue;
                }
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

/// Whether the ASCII-word run `start..end` is part of a path, an identifier
/// or a versioned name rather than prose. Such a run is left verbatim: a
/// stored charter that says `forge_sdk_worker.rs` must not become
/// `forge_sdk_thread.rs`.
fn is_identifier_token(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    let after_next = text[end..].chars().nth(1);
    let glue =
        |ch: Option<char>| matches!(ch, Some(ch) if ch == '_' || ch == '/' || ch.is_ascii_digit());
    if glue(before) || glue(after) {
        return true;
    }
    // A dot joins names (`worker.rs`, `foo.worker`) but ends a sentence
    // (`the workers. Then`). It joins when an alphanumeric sits on its far
    // side with no space in between.
    if after == Some('.') && after_next.is_some_and(|ch| ch.is_ascii_alphanumeric()) {
        return true;
    }
    if before == Some('.')
        && start > 0
        && text[..start - 1].chars().next_back().is_some_and(|ch| ch.is_ascii_alphanumeric())
    {
        return true;
    }
    false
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
                "resume_kick": "resume the workers",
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
        {
            let txn = db.database().begin_read().expect("read");
            let dynamic = txn.open_table(DYNAMIC_WORKERS).expect("dynamic");
            let row: Value = serde_json::from_slice(
                dynamic.get(("catalog-key", "steward")).expect("get").expect("row").value(),
            )
            .expect("decode");
            assert_eq!(row["charter"], "The orchestrator's thread.", "charter rewritten");
            assert_eq!(row["kick"], "ask the orchestrator", "kick rewritten");
            assert_eq!(row["resume_kick"], "resume the threads", "resume kick rewritten");
        }
        assert!(outcome.other_rows_rewritten >= 5, "task, archive, history, handoff, review");

        let seat = read_session(&db, "Busytools", "forge", "orchestrator").expect("re-keyed seat");
        assert_eq!(seat["session_id"], "s-seat", "the occupant survives the re-key");
        let charter = seat["charter"].as_str().expect("charter");
        assert!(
            charter.contains("Threads report to the orchestrator"),
            "the seat noun in the charter is rewritten: {charter}"
        );
        assert!(charter.contains("Lead the project"), "the imperative keeps its verb: {charter}");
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
        // The verb and typographic senses of `lead` stay.
        assert_eq!(
            rewrite_seat_text("Lead with the recommendation, never lead with a patch."),
            "Lead with the recommendation, never lead with a patch."
        );
        assert_eq!(rewrite_seat_text("a bold lead-in"), "a bold lead-in");
        assert_eq!(
            rewrite_seat_text("You are the lead - in this project."),
            "You are the orchestrator - in this project."
        );
        assert_eq!(
            rewrite_seat_text("You are the lead in this project."),
            "You are the orchestrator in this project."
        );
        assert_eq!(
            rewrite_seat_text("Lead in a way that builds trust."),
            "Lead in a way that builds trust."
        );
        assert_eq!(
            rewrite_seat_text("You are the lead through the migration."),
            "You are the orchestrator through the migration."
        );
        assert_eq!(
            rewrite_seat_text("the path leads through the mountains"),
            "the path leads through the mountains"
        );
        assert_eq!(rewrite_seat_text("Lead through the change."), "Lead through the change.");
        // Transitive and prepositional verbs keep their word.
        assert_eq!(
            rewrite_seat_text("Lead the port batch to completion."),
            "Lead the port batch to completion."
        );
        assert_eq!(
            rewrite_seat_text("this leads into the next phase"),
            "this leads into the next phase"
        );
        assert_eq!(
            rewrite_seat_text("Never lead the team into a corner."),
            "Never lead the team into a corner."
        );
        // The noun still follows its article.
        assert_eq!(
            rewrite_seat_text("The lead the team appointed speaks."),
            "The orchestrator the team appointed speaks."
        );
        assert_eq!(
            rewrite_seat_text("Leads report to the lead."),
            "Orchestrators report to the orchestrator."
        );
        // A platform's or runtime's worker is not a forge seat.
        assert_eq!(
            rewrite_seat_text("The web worker and the web workers stay; the worker goes."),
            "The web worker and the web workers stay; the thread goes."
        );
        assert_eq!(
            rewrite_seat_text("A service worker and an OS worker thread."),
            "A service worker and an OS worker thread."
        );
        // The Go qualifier sits two words back in the documented phrase.
        assert_eq!(
            rewrite_seat_text("Go concurrency worker pools are described there."),
            "Go concurrency worker pools are described there."
        );
    }

    /// Paths and identifiers inside stored text are not seats: a charter
    /// that names `forge_sdk_worker.rs` keeps its path, while the prose
    /// around it still moves. A sentence-ending period is not an extension.
    #[test]
    fn seat_text_keeps_paths_and_identifiers() {
        assert_eq!(
            rewrite_seat_text(
                "Start in store/reserved_label.rs and read forge_sdk_worker.rs; worker.rs too."
            ),
            "Start in store/reserved_label.rs and read forge_sdk_worker.rs; worker.rs too."
        );
        assert_eq!(
            rewrite_seat_text("The workers. The lead. Workers build."),
            "The threads. The orchestrator. Threads build."
        );
        assert_eq!(
            rewrite_seat_text("set worker_limit and max_workers"),
            "set worker_limit and max_workers"
        );
        // A filename followed by sentence punctuation keeps the whole name.
        assert_eq!(rewrite_seat_text("see worker.rs. Then go"), "see worker.rs. Then go");
    }

    /// The follow-up's text pass rewrites the three seat-reference forms the
    /// first pass skipped, and leaves every generic sense of `lead` and
    /// `worker` alone.
    #[test]
    fn lead_forms_text_rewrites_the_skipped_forms_and_keeps_the_generic_senses() {
        let projects = [
            project("catalog-key", "Busytools", "forge"),
            project("bb", "Busytools", "busyblocks"),
        ];
        // The shape a live busyblocks kick carries - "send the orchestrator
        // (Busytools/busyblocks/lead) a one-line channel test with
        // agents__send_message" - shortened here.
        assert_eq!(
            rewrite_lead_references(
                "send the orchestrator (Busytools/busyblocks/lead) a channel test",
                &projects,
                true
            ),
            "send the orchestrator (Busytools/busyblocks/orchestrator) a channel test"
        );
        // `<project>/lead` with no org segment.
        assert_eq!(
            rewrite_lead_references("ask busyblocks/lead first", &projects, true),
            "ask busyblocks/orchestrator first"
        );
        // A backticked label.
        assert_eq!(
            rewrite_lead_references(
                "Report to the lead (org Busytools, project forge, label `lead`) with the verdict.",
                &projects,
                true
            ),
            "Report to the lead (org Busytools, project forge, label `orchestrator`) with the verdict."
        );
        // The shape a live busymail kick carries - "Reply to the orchestrator
        // (org Busytools, project busymail, label lead) with one line on
        // state and what you did." - shortened here; the next word after
        // the `)` reads as the verb `lead with`.
        assert_eq!(
            rewrite_lead_references(
                "Reply to the orchestrator (org Busytools, project forge, label lead) with one line.",
                &projects,
                true
            ),
            "Reply to the orchestrator (org Busytools, project forge, label orchestrator) with one line."
        );
        assert_eq!(
            rewrite_lead_references("the `lead` label moves", &projects, true),
            "the `orchestrator` label moves"
        );
        // Markdown emphasis around the label word is punctuation, not part
        // of it: `**label:** lead` still carries a label value.
        assert_eq!(
            rewrite_lead_references("**label:** lead)", &projects, true),
            "**label:** orchestrator)"
        );
        assert_eq!(
            rewrite_lead_references("label: lead and label = lead", &projects, true),
            "label: orchestrator and label = orchestrator"
        );
        assert_eq!(
            rewrite_lead_references("_label:_ lead", &projects, true),
            "_label:_ orchestrator"
        );
        // The generic senses stay: the verb, the typographic noun, a worker
        // that names no seat, a CSS class, a code identifier, a path
        // segment that is no configured project, and a file name.
        assert_eq!(
            rewrite_lead_references(
                "Lead with strength. tech lead. crawler workers. the .lead class; `lead()` and `lead-in`; docs/lead and forge/lead.rs.",
                &projects,
                true
            ),
            "Lead with strength. tech lead. crawler workers. the .lead class; `lead()` and `lead-in`; docs/lead and forge/lead.rs."
        );
        assert_eq!(
            rewrite_lead_references("no seat words here", &projects, true),
            "no seat words here"
        );
        // With a live `lead` thread the label forms are ambiguous and stay;
        // the path form moves because a label cannot contain `/`.
        assert_eq!(
            rewrite_lead_references("label lead) and the `lead` label", &projects, false),
            "label lead) and the `lead` label"
        );
        assert_eq!(
            rewrite_lead_references("(Busytools/forge/lead) moves", &projects, false),
            "(Busytools/forge/orchestrator) moves"
        );
        // Only a whole address moves: a deeper path or a URL tail is not
        // one, while the same address between brackets is.
        assert_eq!(
            rewrite_lead_references("x/Busytools/forge/lead", &projects, true),
            "x/Busytools/forge/lead"
        );
        assert_eq!(
            rewrite_lead_references(
                "see https://github.com/busytools/forge/lead for it",
                &projects,
                true
            ),
            "see https://github.com/busytools/forge/lead for it"
        );
        // A URL earlier in the same text must not disable a later address.
        assert_eq!(
            rewrite_lead_references(
                "see https://example.com/docs and message Busytools/forge/lead",
                &projects,
                true
            ),
            "see https://example.com/docs and message Busytools/forge/orchestrator"
        );
        // Punctuation inside a URL is not an address boundary: the scheme
        // in the same token rejects the whole token.
        for url in [
            "https://example.com/(Busytools/forge/lead)",
            "https://example.com/[Busytools/forge/lead]",
            "https://example.com/;Busytools/forge/lead",
            "https://example.com/*Busytools/forge/lead",
        ] {
            assert_eq!(rewrite_lead_references(url, &projects, true), url, "{url}");
        }
        // A path glued into a relative path or a word is not a seat address.
        assert_eq!(
            rewrite_lead_references("../Busytools/forge/lead", &projects, true),
            "../Busytools/forge/lead"
        );
        assert_eq!(
            rewrite_lead_references("word.Busytools/forge/lead", &projects, true),
            "word.Busytools/forge/lead"
        );
        // A multi-byte whitespace before an address is a boundary: it must
        // neither panic nor change the decision (U+00A0, U+3000).
        assert_eq!(
            rewrite_lead_references("see\u{a0}docs/lead", &projects, true),
            "see\u{a0}docs/lead"
        );
        assert_eq!(
            rewrite_lead_references("see\u{3000}docs/lead", &projects, true),
            "see\u{3000}docs/lead"
        );
        assert_eq!(
            rewrite_lead_references("see\u{a0}Busytools/forge/lead", &projects, true),
            "see\u{a0}Busytools/forge/orchestrator"
        );
        assert_eq!(
            rewrite_lead_references("see\u{3000}Busytools/forge/lead", &projects, true),
            "see\u{3000}Busytools/forge/orchestrator"
        );
        assert_eq!(
            rewrite_lead_references("**Busytools/forge/lead**", &projects, true),
            "**Busytools/forge/orchestrator**"
        );
        // An underscore-italicised address is left as it is: `_` is part of
        // the address alphabet, so it cannot be a boundary, and the chosen
        // form is not to treat it as emphasis.
        assert_eq!(
            rewrite_lead_references("_Busytools/forge/lead_", &projects, true),
            "_Busytools/forge/lead_"
        );
        // A third org's project is not this seat.
        assert_eq!(
            rewrite_lead_references("OtherOrg/forge/lead", &projects, true),
            "OtherOrg/forge/lead"
        );
        // A sentence-ending period and the end of the input both end the
        // address; the cap variants follow the stored spelling.
        assert_eq!(
            rewrite_lead_references("send Busytools/forge/lead.", &projects, true),
            "send Busytools/forge/orchestrator."
        );
        assert_eq!(
            rewrite_lead_references("send Busytools/forge/lead", &projects, true),
            "send Busytools/forge/orchestrator"
        );
        assert_eq!(
            rewrite_lead_references("Busytools/forge/Lead", &projects, true),
            "Busytools/forge/Orchestrator"
        );
        assert_eq!(
            rewrite_lead_references("Busytools/forge/LEAD", &projects, true),
            "Busytools/forge/ORCHESTRATOR"
        );
    }

    /// A stored thread still carrying the old seat label as `lead`, `Lead`
    /// or `LEAD` makes the bare and backticked forms ambiguous in every
    /// family: they may name that live thread, so the pass skips them,
    /// still rewrites path forms, and withholds its stamp so the next boot
    /// retries.
    #[test]
    fn a_live_old_seat_label_skips_the_label_forms() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "Lead",
            serde_json::json!({
                "session_id": "s-live",
                "kick": "reply to `lead` with the verdict",
            }),
        );
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "message (Busytools/forge/lead) and label `lead` the verdict",
            }),
        );
        seed_dynamic(
            &db,
            "catalog-key",
            "steward",
            serde_json::json!({
                "project_key": "catalog-key",
                "label": "steward",
                "charter": "see `lead` first",
                "kick": "ask (Busytools/forge/lead) first",
                "interactive": false,
            }),
        );
        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "forge",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "report to `lead` with the verdict at (Busytools/forge/lead)",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": null,
                "wake": true,
            }))
            .expect("cron bytes"),
        );

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert!(outcome.pending.label_forms, "the label forms are pending");
        assert_eq!(outcome.sessions_rewritten, 1, "only the path row moves");
        assert_eq!(outcome.dynamic_rewritten, 1, "only the dynamic path row moves");
        assert_eq!(outcome.crons_rewritten, 1, "only the cron path moves");
        assert!(
            lead_forms_applied_at(&db).expect("stamp").is_none(),
            "a pass that skipped forms withholds its stamp"
        );

        let live = read_session(&db, "Busytools", "forge", "Lead").expect("live row");
        assert_eq!(
            live["kick"], "reply to `lead` with the verdict",
            "the backticked form may name the live thread and stays"
        );
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth row");
        assert_eq!(
            growth["kick"], "message (Busytools/forge/orchestrator) and label `lead` the verdict",
            "the path form moves; the backticked label stays"
        );
        {
            let txn = db.database().begin_read().expect("read");
            let dynamic = txn.open_table(DYNAMIC_WORKERS).expect("dynamic");
            let row: Value = serde_json::from_slice(
                dynamic.get(("catalog-key", "steward")).expect("get").expect("row").value(),
            )
            .expect("decode");
            assert_eq!(row["charter"], "see `lead` first", "the dynamic label form stays");
            assert_eq!(row["kick"], "ask (Busytools/forge/orchestrator) first");
        }
        let cron = read_bytes(&db, CRONS, "cron-1").expect("cron row");
        assert_eq!(
            cron["prompt"], "report to `lead` with the verdict at (Busytools/forge/orchestrator)",
            "the cron prompt keeps its label form and rewrites its path"
        );

        // The next boot retries: the path form is idempotent and the pass is
        // still pending on the live label.
        let again = migrate_lead_forms(&db, &projects()).expect("retry");
        assert!(!again.already_applied, "an unstamped store is retried");
        assert!(again.pending.label_forms);
        assert_eq!(again.sessions_rewritten, 0, "the rewritten path form is idempotent");
        assert!(lead_forms_applied_at(&db).expect("stamp").is_none());
    }

    /// Each skipped form seeded in a store is rewritten, the generic senses
    /// survive, the pass stamps itself once, and a second call reports no
    /// change.
    #[test]
    fn a_store_with_the_skipped_lead_forms_is_rewritten_once() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        let generic = "Lead with strength. tech lead. crawler workers. the .lead class.";
        seed_session(
            &db,
            "Busytools",
            "forge",
            "orchestrator",
            serde_json::json!({
                "session_id": "s-seat",
                "charter": format!("{generic} Lead the port batch to completion."),
                "kick": "send the orchestrator (Busytools/forge/lead) a channel test",
            }),
        );
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "Reply to the orchestrator (org Busytools, project forge, label lead) with one line.",
                "resume_kick": "Report to `lead` with the PR number.",
                "charter": format!("{generic} Report at Busytools/forge/lead."),
            }),
        );
        seed_dynamic(
            &db,
            "catalog-key",
            "steward",
            serde_json::json!({
                "project_key": "catalog-key",
                "label": "steward",
                "charter": "The `lead` label, with Lead with strength.",
                "kick": "ask forge/lead first",
                "interactive": false,
            }),
        );

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert!(!outcome.already_applied);
        assert_eq!(outcome.sessions_rewritten, 2, "both session rows");
        assert_eq!(outcome.dynamic_rewritten, 1, "the dynamic row");
        assert_eq!(outcome.crons_rewritten, 0, "no crons in this store");
        assert_eq!(outcome.skipped, 0);

        let seat = read_session(&db, "Busytools", "forge", "orchestrator").expect("seat row");
        assert_eq!(
            seat["kick"], "send the orchestrator (Busytools/forge/orchestrator) a channel test",
            "the path-glued address is rewritten"
        );
        assert_eq!(
            seat["charter"],
            format!("{generic} Lead the port batch to completion."),
            "the generic senses and the verb keep their words"
        );

        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth row");
        assert_eq!(
            growth["kick"],
            "Reply to the orchestrator (org Busytools, project forge, label orchestrator) with one line.",
            "the bare label in an address is rewritten past the `)`"
        );
        assert_eq!(
            growth["resume_kick"], "Report to `orchestrator` with the PR number.",
            "the backticked label is rewritten"
        );
        assert_eq!(
            growth["charter"],
            format!("{generic} Report at Busytools/forge/orchestrator."),
            "the session charter is rewritten too, and the generic senses stay"
        );

        {
            let txn = db.database().begin_read().expect("read");
            let dynamic = txn.open_table(DYNAMIC_WORKERS).expect("dynamic");
            let row: Value = serde_json::from_slice(
                dynamic.get(("catalog-key", "steward")).expect("get").expect("row").value(),
            )
            .expect("decode");
            assert_eq!(
                row["kick"], "ask forge/orchestrator first",
                "the dynamic kick is rewritten"
            );
            assert_eq!(
                row["charter"], "The `orchestrator` label, with Lead with strength.",
                "the dynamic charter is rewritten too, and the verb stays"
            );
        }

        let stamp = lead_forms_applied_at(&db).expect("stamp").expect("stamped");
        time::OffsetDateTime::parse(&stamp, &time::format_description::well_known::Rfc3339)
            .expect("the stamp is RFC 3339");

        let again = migrate_lead_forms(&db, &projects()).expect("second run");
        assert!(again.already_applied, "a stamped store is left alone");
        assert_eq!(again.sessions_rewritten, 0);
        assert_eq!(again.dynamic_rewritten, 0);
        assert_eq!(again.crons_rewritten, 0);
        assert_eq!(
            lead_forms_applied_at(&db).expect("stamp"),
            Some(stamp),
            "the stamp is unchanged"
        );
    }

    /// An address naming a project absent from the config is left, and the
    /// pass still stamps: the stamp means a later config change does not
    /// revisit it.
    #[test]
    fn an_unconfigured_project_is_left_and_does_not_block_the_stamp() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "message RemovedOrg/removed/lead now",
            }),
        );

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert_eq!(outcome.sessions_rewritten, 0, "the unresolvable address stays");
        assert!(!outcome.pending.any(), "an unresolved project is not pending");
        assert!(lead_forms_applied_at(&db).expect("stamp").is_some());
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth");
        assert_eq!(growth["kick"], "message RemovedOrg/removed/lead now");

        // A later pass with the project now configured must not revisit
        // it: the stamp means a config change needs the v2 row cleared.
        let configured = [
            project("catalog-key", "Busytools", "forge"),
            project("removed-key", "RemovedOrg", "removed"),
        ];
        let again = migrate_lead_forms(&db, &configured).expect("second pass");
        assert!(again.already_applied, "the stamp blocks a later config change");
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth");
        assert_eq!(growth["kick"], "message RemovedOrg/removed/lead now", "the row is unchanged");
    }

    /// Once the old-label row is gone - the despawn action - the next pass
    /// reaches the stamp and rewrites the forms it had skipped.
    #[test]
    fn removing_the_old_label_row_lets_the_next_pass_stamp() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-live"}),
        );
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "label `lead` now",
            }),
        );

        let first = migrate_lead_forms(&db, &projects()).expect("first pass");
        assert!(first.pending.label_forms);
        assert!(lead_forms_applied_at(&db).expect("stamp").is_none());
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth");
        assert_eq!(growth["kick"], "label `lead` now", "the label form is skipped");

        // A despawn goes through the production delete on the sessions
        // table, which removes the stored row.
        assert!(
            crate::store::sessions::delete(&db, "Busytools", "forge", "lead").expect("delete"),
            "the old-label row existed"
        );

        let second = migrate_lead_forms(&db, &projects()).expect("second pass");
        assert!(!second.pending.any(), "the ambiguity is gone");
        assert_eq!(second.sessions_rewritten, 1);
        assert!(lead_forms_applied_at(&db).expect("stamp").is_some());
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth");
        assert_eq!(growth["kick"], "label `orchestrator` now");
    }

    /// The ambiguity source can be the dynamic half: a dynamic row whose
    /// own key label is the old seat blocks the label forms exactly like a
    /// session row, with the session kick's label forms left untouched and
    /// the stamp withheld.
    #[test]
    fn a_dynamic_row_keeping_the_old_label_blocks_the_label_forms() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_dynamic(
            &db,
            "catalog-key",
            "lead",
            serde_json::json!({
                "project_key": "catalog-key",
                "label": "lead",
                "charter": "a live thread",
                "interactive": false,
            }),
        );
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "label `lead` and (Busytools/forge/lead)",
            }),
        );

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert!(outcome.pending.label_forms, "the dynamic row blocks the label forms");
        assert!(lead_forms_applied_at(&db).expect("stamp").is_none());
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth");
        assert_eq!(
            growth["kick"], "label `lead` and (Busytools/forge/orchestrator)",
            "the label form stays and the path form moves"
        );
    }

    /// The `LEAD` spelling is one of the three the guard matches: a row
    /// labelled `LEAD` blocks the label forms and withholds the stamp.
    #[test]
    fn a_lead_uppercase_label_blocks_the_label_forms() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "LEAD",
            serde_json::json!({"session_id": "s-live"}),
        );
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "label `lead` and (Busytools/forge/lead)",
            }),
        );

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert!(outcome.pending.label_forms, "`LEAD` is a blocking spelling");
        assert!(lead_forms_applied_at(&db).expect("stamp").is_none());
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth");
        assert_eq!(
            growth["kick"], "label `lead` and (Busytools/forge/orchestrator)",
            "the label form stays and the path form moves"
        );
    }

    /// Only the three spellings the rewrite matches block the pass: a
    /// label like `LeAd` is not one of them, so the label forms still
    /// rewrite and the pass stamps.
    #[test]
    fn a_casing_the_rewrite_never_matches_does_not_block() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "LeAd",
            serde_json::json!({"session_id": "s-other"}),
        );
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "label `lead` and (Busytools/forge/lead)",
            }),
        );

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert!(!outcome.pending.label_forms, "`LeAd` is not a spelling the rewrite matches");
        assert!(lead_forms_applied_at(&db).expect("stamp").is_some());
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth");
        assert_eq!(growth["kick"], "label `orchestrator` and (Busytools/forge/orchestrator)");
    }

    /// A crons table under another redb type is a pending case: the pass
    /// rewrites what it can, withholds its stamp, and the next call
    /// retries.
    #[test]
    fn an_unreadable_crons_table_withholds_the_stamp() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "message (Busytools/forge/lead) now",
            }),
        );
        {
            let txn = db.database().begin_write().expect("begin");
            {
                // A key type this build does not read; redb rejects the
                // mismatch when the table is opened.
                let mut table = txn
                    .open_table(TableDefinition::<[u8; 16], &[u8]>::new("crons"))
                    .expect("mismatched crons");
                table.insert([0xFF; 16], b"not a cron".as_slice()).expect("plant");
            }
            txn.commit().expect("commit");
        }

        // redb type-checks at open: the mismatch is what the reader sees.
        {
            let txn = db.database().begin_read().expect("read");
            let opened = txn.open_table(CRONS).err();
            assert!(
                matches!(opened, Some(redb::TableError::TableTypeMismatch { .. })),
                "the unreadable case is a type mismatch at open: {opened:?}"
            );
        }

        let outcome = migrate_lead_forms(&db, &projects()).expect("the pass completes");
        assert!(outcome.pending.crons_unreadable);
        assert!(!outcome.pending.label_forms);
        assert_eq!(outcome.sessions_rewritten, 1, "the readable families still rewrite");
        assert!(
            lead_forms_applied_at(&db).expect("stamp").is_none(),
            "an unreadable crons table withholds the stamp"
        );
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth");
        assert_eq!(growth["kick"], "message (Busytools/forge/orchestrator) now");

        let again = migrate_lead_forms(&db, &projects()).expect("the retry completes");
        assert!(!again.already_applied, "an unstamped store is retried");
        assert!(again.pending.crons_unreadable);
        assert_eq!(again.sessions_rewritten, 0, "the rewrite is idempotent");
        assert!(lead_forms_applied_at(&db).expect("stamp").is_none());
    }

    /// A store with rows but no seat-reference form is still stamped, the
    /// rows are untouched, and a second call reports no change.
    #[test]
    fn a_store_with_nothing_to_rewrite_still_stamps() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "charter": "Lead with strength. tech lead. crawler workers.",
                "kick": "a bold lead-in and the .lead class",
            }),
        );
        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "forge",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "Lead with strength.",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": null,
                "wake": true,
            }))
            .expect("cron bytes"),
        );
        let raw_session = || {
            let txn = db.database().begin_read().expect("read");
            let table = txn.open_table(SESSIONS).expect("sessions");
            table
                .get(("Busytools", "forge", "growth"))
                .expect("get")
                .map(|value| value.value().to_vec())
        };
        let raw_cron = || {
            let txn = db.database().begin_read().expect("read");
            let table = txn.open_table(CRONS).expect("crons");
            table.get("cron-1").expect("get").map(|value| value.value().to_vec())
        };
        let session_before = raw_session();
        let cron_before = raw_cron();

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert_eq!(outcome.sessions_rewritten, 0);
        assert_eq!(outcome.dynamic_rewritten, 0);
        assert_eq!(outcome.crons_rewritten, 0);
        assert_eq!(raw_session(), session_before, "nothing to rewrite leaves the row as it was");
        assert_eq!(raw_cron(), cron_before, "the cron prompt is untouched");
        let stamp = lead_forms_applied_at(&db).expect("stamp").expect("stamped");

        let again = migrate_lead_forms(&db, &projects()).expect("second run");
        assert!(again.already_applied, "a stamped store is left alone");
        assert_eq!(again.sessions_rewritten, 0);
        assert_eq!(
            lead_forms_applied_at(&db).expect("stamp"),
            Some(stamp),
            "the stamp is unchanged"
        );
    }

    /// Handoff briefs and task prose are records: the follow-up never opens
    /// those tables, so their wording survives whatever forms it carries.
    #[test]
    fn record_prose_keeps_its_lead_wording() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        let handoff_key = "Busytools\u{0}forge\u{0}lead\u{0}2026-01-01T00:00:00Z\u{0}s-new";
        seed_row(
            &db,
            HANDOFFS,
            handoff_key,
            serde_json::json!({
                "record": {
                    "brief": "report to the lead (org Busytools, project forge, label lead)",
                    "slot": {"org": "Busytools", "project": "forge", "label": "lead"},
                },
                "predecessor_reads": [],
            }),
        );
        seed_row(
            &db,
            TASKS,
            "forge\u{0}t-1",
            serde_json::json!({
                "id": "t-1",
                "project_name": "forge",
                "subject": "the lead's row",
                "detail": "waiting on the lead (Busytools/forge/lead)",
            }),
        );
        let history_key = "forge\u{0}t-1\u{0}0000000000000000000000000000000000000001";
        seed_row(
            &db,
            TASK_HISTORY,
            history_key,
            serde_json::json!({
                "task_id": "t-1",
                "project_name": "forge",
                "from": null,
                "to": "waiting",
                "at": {"secs_since_epoch": 1, "nanos_since_epoch": 0},
                "by": {"seat": {"org": "Busytools", "project": "forge", "label": "steward"}},
                "note": "the lead (Busytools/forge/lead)",
            }),
        );
        let thread = serde_json::to_vec(&serde_json::json!([{
            "id": "th-1",
            "comments": [{
                "author": {"Agent": {"label": "steward"}},
                "text": "the lead (org Busytools, project forge, label lead)",
            }],
        }]))
        .expect("thread bytes");
        let review = serde_json::to_vec(&serde_json::json!([{
            "id": "rev-1",
            "verb": "comment",
            "comments": [{
                "author": {"Agent": {"label": "steward"}},
                "text": "the lead (Busytools/forge/lead)",
            }],
        }]))
        .expect("review bytes");
        seed_pair_row(&db, REVIEW_THREADS, "forge", "branch", &thread);
        seed_pair_row(&db, REVIEWS, "forge", "branch", &review);

        let handoff_before = read_bytes(&db, HANDOFFS, handoff_key);
        let task_before = read_bytes(&db, TASKS, "forge\u{0}t-1");
        let history_before = read_bytes(&db, TASK_HISTORY, history_key);
        let thread_before = read_pair_bytes(&db, REVIEW_THREADS, "forge", "branch");
        let review_before = read_pair_bytes(&db, REVIEWS, "forge", "branch");

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert_eq!(outcome.sessions_rewritten, 0);
        assert_eq!(outcome.crons_rewritten, 0);
        assert_eq!(
            read_bytes(&db, HANDOFFS, handoff_key),
            handoff_before,
            "the handoff brief is a record"
        );
        assert_eq!(
            read_bytes(&db, TASKS, "forge\u{0}t-1"),
            task_before,
            "the task prose is a record"
        );
        assert_eq!(
            read_bytes(&db, TASK_HISTORY, history_key),
            history_before,
            "the history prose is a record"
        );
        assert_eq!(
            read_pair_bytes(&db, REVIEW_THREADS, "forge", "branch"),
            thread_before,
            "the review thread prose is a record"
        );
        assert_eq!(
            read_pair_bytes(&db, REVIEWS, "forge", "branch"),
            review_before,
            "the review prose is a record"
        );
    }

    /// A cron fires its stored prompt as a turn, so the follow-up rewrites
    /// the same address forms there. The description is a record and stays.
    #[test]
    fn stored_cron_prompts_are_rewritten_by_the_follow_up() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "forge",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "message (Busytools/forge/lead) and report to `lead` with the verdict. Lead with strength.",
                "description": "the lead's sweep",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": null,
                "wake": true,
            }))
            .expect("cron bytes"),
        );

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert_eq!(outcome.crons_rewritten, 1, "the cron prompt is rewritten");

        let cron = read_bytes(&db, CRONS, "cron-1").expect("cron row");
        assert_eq!(
            cron["prompt"],
            "message (Busytools/forge/orchestrator) and report to `orchestrator` with the verdict. Lead with strength."
        );
        assert_eq!(cron["description"], "the lead's sweep", "the description is a record");
        assert!(lead_forms_applied_at(&db).expect("stamp").is_some());

        let again = migrate_lead_forms(&db, &projects()).expect("second run");
        assert!(again.already_applied, "a stamped store is left alone");
        assert_eq!(again.crons_rewritten, 0);
    }

    /// The postcondition must not create a table the store did not have. A
    /// write transaction creates a table it opens: on a store the
    /// retired-table drop has not yet marked, the recreated empty table is
    /// deleted and compacted once; on a marked store it lingers forever,
    /// because the drop never looks at it again.
    #[test]
    fn the_pass_leaves_absent_tables_absent() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert_eq!(outcome.sessions_rewritten, 0);
        assert!(lead_forms_applied_at(&db).expect("stamp").is_some());

        let txn = db.database().begin_read().expect("read");
        for (name, opened) in [
            ("sessions", txn.open_table(SESSIONS).err()),
            ("dynamic_workers", txn.open_table(DYNAMIC_WORKERS).err()),
            ("crons", txn.open_table(CRONS).err()),
        ] {
            assert!(
                matches!(opened, Some(redb::TableError::TableDoesNotExist(_))),
                "the pass must not create `{name}`: {opened:?}"
            );
        }
    }

    /// The presence flags are per table: a session-only store rewrites and
    /// stamps, and leaves dynamic_workers and crons absent.
    #[test]
    fn a_session_only_store_leaves_the_other_tables_absent() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "message (Busytools/forge/lead) now",
            }),
        );

        let outcome = migrate_lead_forms(&db, &projects()).expect("migration");
        assert_eq!(outcome.sessions_rewritten, 1);
        assert!(!outcome.pending.any(), "a clean pass stamps");
        assert!(lead_forms_applied_at(&db).expect("stamp").is_some());

        let txn = db.database().begin_read().expect("read");
        assert!(txn.open_table(SESSIONS).is_ok(), "the sessions table stays");
        for (name, opened) in [
            ("dynamic_workers", txn.open_table(DYNAMIC_WORKERS).err()),
            ("crons", txn.open_table(CRONS).err()),
        ] {
            assert!(
                matches!(opened, Some(redb::TableError::TableDoesNotExist(_))),
                "the pass must not create `{name}`: {opened:?}"
            );
        }
    }

    /// The boot runs the first pass and then the follow-up: a pre-cut store
    /// comes out with both the re-key and the skipped text forms corrected.
    #[test]
    fn the_follow_up_runs_after_the_first_pass_on_one_boot() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({
                "session_id": "s-seat",
                "charter": "The lead's threads report to the lead.",
                "kick": "message (Busytools/forge/lead) and report to `lead` with the verdict",
            }),
        );

        migrate_reserved_label(&db, &projects()).expect("first pass");
        migrate_lead_forms(&db, &projects()).expect("follow-up");

        let seat = read_session(&db, "Busytools", "forge", "orchestrator").expect("re-keyed seat");
        assert_eq!(seat["charter"], "The orchestrator's threads report to the orchestrator.");
        assert_eq!(
            seat["kick"],
            "message (Busytools/forge/orchestrator) and report to `orchestrator` with the verdict",
            "the follow-up rewrites what the first pass left"
        );
    }

    /// A postcondition the rewritten store cannot meet aborts before the
    /// version stamp: `apply` returns the error with its transaction
    /// uncommitted, so a boot that failed the check changes nothing.
    #[test]
    fn a_lead_forms_postcondition_that_cannot_hold_does_not_stamp() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "send the orchestrator (Busytools/forge/lead) a channel test",
            }),
        );
        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "forge",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "report to `lead` with the verdict",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": null,
                "wake": true,
            }))
            .expect("cron bytes"),
        );
        let rows = read_lead_forms_rows(&db).expect("rows");
        let mut plan = build_lead_forms_plan(&rows, &projects()).expect("plan");
        // The shape a half-written pass would leave: the rows still name the
        // dead seat and nothing was written.
        plan.sessions.clear();
        plan.crons.clear();

        let error = apply_lead_forms(&db, &plan, &projects()).expect_err("the postcondition fails");
        assert!(
            error.to_string().contains("sessions:Busytools/forge/growth"),
            "the message names the session row: {error}"
        );
        assert!(
            error.to_string().contains("crons:cron-1"),
            "the message names the cron row: {error}"
        );
        assert!(
            lead_forms_applied_at(&db).expect("read the stamp").is_none(),
            "a failed postcondition must not stamp the migration"
        );
    }

    /// A postcondition the real plan cannot meet leaves every row
    /// byte-identical and unstamped; the retry, which plans the row that
    /// appeared between the read and the write, succeeds.
    #[test]
    fn a_lead_forms_failure_rolls_back_and_the_retry_succeeds() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "send the orchestrator (Busytools/forge/lead) a channel test",
            }),
        );
        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "forge",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "report to `lead` with the verdict",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": null,
                "wake": true,
            }))
            .expect("cron bytes"),
        );
        let raw_session = |org: &str, project: &str, label: &str| {
            let txn = db.database().begin_read().expect("read");
            let table = txn.open_table(SESSIONS).expect("sessions");
            table.get((org, project, label)).expect("get").map(|value| value.value().to_vec())
        };
        let raw_cron = || {
            let txn = db.database().begin_read().expect("read");
            let table = txn.open_table(CRONS).expect("crons");
            table.get("cron-1").expect("get").map(|value| value.value().to_vec())
        };
        let session_before = raw_session("Busytools", "forge", "growth");
        let cron_before = raw_cron();

        let rows = read_lead_forms_rows(&db).expect("rows");
        let plan = build_lead_forms_plan(&rows, &projects()).expect("plan");
        // A second writer lands a row between the read and the write.
        seed_session(
            &db,
            "Busytools",
            "forge",
            "late",
            serde_json::json!({
                "session_id": "s-late",
                "kick": "message (Busytools/forge/lead) too",
            }),
        );

        let error = apply_lead_forms(&db, &plan, &projects()).expect_err("the late row fails it");
        assert!(
            error.to_string().contains("sessions:Busytools/forge/late"),
            "the message names the row the plan never saw: {error}"
        );
        assert!(
            lead_forms_applied_at(&db).expect("stamp").is_none(),
            "a failed postcondition must not stamp the migration"
        );
        assert_eq!(
            raw_session("Busytools", "forge", "growth"),
            session_before,
            "the aborted transaction left the planned row byte-identical"
        );
        assert_eq!(raw_cron(), cron_before, "the cron row is untouched too");

        let outcome = migrate_lead_forms(&db, &projects()).expect("the retry succeeds");
        assert_eq!(outcome.sessions_rewritten, 2, "the planned row and the late one");
        assert_eq!(outcome.crons_rewritten, 1);
        assert!(lead_forms_applied_at(&db).expect("stamp").is_some());
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth");
        assert_eq!(
            growth["kick"],
            "send the orchestrator (Busytools/forge/orchestrator) a channel test"
        );
        let late = read_session(&db, "Busytools", "forge", "late").expect("late");
        assert_eq!(late["kick"], "message (Busytools/forge/orchestrator) too");
    }

    /// An undecodable row is skipped and reported, exempt from the
    /// postcondition; the readable rows still migrate.
    #[test]
    fn an_undecodable_row_is_skipped_by_the_lead_forms_pass() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        {
            let txn = db.database().begin_write().expect("begin");
            {
                let mut table = txn.open_table(SESSIONS).expect("sessions");
                table
                    .insert(("Busytools", "forge", "broken"), "not a session".as_bytes())
                    .expect("insert corrupt row");
            }
            txn.commit().expect("commit");
        }
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "send the orchestrator (Busytools/forge/lead) a channel test",
            }),
        );

        let outcome = migrate_lead_forms(&db, &projects()).expect("the migration completes");
        assert_eq!(outcome.skipped, 1, "the undecodable row is reported");
        assert_eq!(outcome.sessions_rewritten, 1, "the readable row still migrates");
        let growth = read_session(&db, "Busytools", "forge", "growth").expect("growth row");
        assert_eq!(
            growth["kick"],
            "send the orchestrator (Busytools/forge/orchestrator) a channel test"
        );
        {
            let txn = db.database().begin_read().expect("read");
            let table = txn.open_table(SESSIONS).expect("sessions");
            assert!(
                table.get(("Busytools", "forge", "broken")).unwrap().is_some(),
                "the skipped row is left as it was",
            );
        }
        assert!(lead_forms_applied_at(&db).expect("stamp").is_some());
    }

    /// A layer that records every event's `event_name`, for the logging
    /// tests.
    #[derive(Clone, Default)]
    struct CapturedEvents(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    struct EventNameVisitor(String);

    impl tracing::field::Visit for EventNameVisitor {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "event_name" {
                self.0 = value.to_owned();
            }
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "event_name" && self.0.is_empty() {
                self.0 = format!("{value:?}").trim_matches('"').to_owned();
            }
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapturedEvents {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut visitor = EventNameVisitor(String::new());
            event.record(&mut visitor);
            if !visitor.0.is_empty() {
                self.0.lock().expect("capture").push(visitor.0);
            }
        }
    }

    impl CapturedEvents {
        fn named(&self, name: &str) -> usize {
            self.0.lock().expect("capture").iter().filter(|logged| *logged == name).count()
        }
    }

    /// Run `f` with a subscriber capturing every event name.
    fn capturing<T>(f: impl FnOnce() -> T) -> (T, CapturedEvents) {
        use tracing_subscriber::layer::SubscriberExt;
        let logged = CapturedEvents::default();
        let subscriber = tracing_subscriber::registry().with(logged.clone());
        let value = tracing::subscriber::with_default(subscriber, f);
        (value, logged)
    }

    /// One line per changed field, even when one row changes several.
    #[test]
    fn the_pass_logs_one_line_per_changed_field() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "charter": "Report at Busytools/forge/lead.",
                "kick": "message (Busytools/forge/lead) now",
            }),
        );

        let (outcome, logged) =
            capturing(|| migrate_lead_forms(&db, &projects()).expect("migration"));
        assert_eq!(outcome.sessions_rewritten, 1);
        assert_eq!(logged.named("lead_forms_row_rewritten"), 2, "charter and kick, one line each");
    }

    /// A pass that never committed logs no rewrite line.
    #[test]
    fn a_failed_apply_logs_no_rewrite_lines() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "growth",
            serde_json::json!({
                "session_id": "s-growth",
                "kick": "message (Busytools/forge/lead) now",
            }),
        );
        let rows = read_lead_forms_rows(&db).expect("rows");
        let plan = build_lead_forms_plan(&rows, &projects()).expect("plan");
        // A second writer lands a row the plan never saw, so apply fails.
        seed_session(
            &db,
            "Busytools",
            "forge",
            "late",
            serde_json::json!({
                "session_id": "s-late",
                "kick": "message (Busytools/forge/lead) too",
            }),
        );

        let (error, logged) =
            capturing(|| apply_lead_forms(&db, &plan, &projects()).expect_err("the late row"));
        assert!(error.to_string().contains("sessions:Busytools/forge/late"), "{error}");
        assert_eq!(
            logged.named("lead_forms_row_rewritten"),
            0,
            "an aborted apply logs no rewrite line"
        );
    }

    fn seed_bytes(db: &Db, definition: TableDefinition<&str, &[u8]>, key: &str, value: &[u8]) {
        let txn = db.database().begin_write().expect("begin");
        {
            let mut table = txn.open_table(definition).expect("table");
            table.insert(key, value).expect("insert");
        }
        txn.commit().expect("commit");
    }

    fn seed_uuid_row(
        db: &Db,
        definition: TableDefinition<[u8; 16], &[u8]>,
        id: uuid::Uuid,
        value: &[u8],
    ) {
        let txn = db.database().begin_write().expect("begin");
        {
            let mut table = txn.open_table(definition).expect("table");
            table.insert(id.as_bytes(), value).expect("insert");
        }
        txn.commit().expect("commit");
    }

    fn seed_pair_row(
        db: &Db,
        definition: TableDefinition<(&str, &str), &[u8]>,
        first: &str,
        second: &str,
        value: &[u8],
    ) {
        let txn = db.database().begin_write().expect("begin");
        {
            let mut table = txn.open_table(definition).expect("table");
            table.insert((first, second), value).expect("insert");
        }
        txn.commit().expect("commit");
    }

    fn seed_text_row(db: &Db, definition: TableDefinition<&str, &str>, key: &str, text: &str) {
        let txn = db.database().begin_write().expect("begin");
        {
            let mut table = txn.open_table(definition).expect("table");
            table.insert(key, text).expect("insert");
        }
        txn.commit().expect("commit");
    }

    fn read_bytes(db: &Db, definition: TableDefinition<&str, &[u8]>, key: &str) -> Option<Value> {
        let txn = db.database().begin_read().expect("read");
        let table = txn.open_table(definition).expect("table");
        table
            .get(key)
            .expect("get")
            .map(|value| serde_json::from_slice(value.value()).expect("decode"))
    }

    fn read_uuid_bytes(
        db: &Db,
        definition: TableDefinition<[u8; 16], &[u8]>,
        id: uuid::Uuid,
    ) -> Option<Value> {
        let txn = db.database().begin_read().expect("read");
        let table = txn.open_table(definition).expect("table");
        table
            .get(id.as_bytes())
            .expect("get")
            .map(|value| serde_json::from_slice(value.value()).expect("decode"))
    }

    fn read_text_row(db: &Db, definition: TableDefinition<&str, &str>, key: &str) -> Option<Value> {
        let txn = db.database().begin_read().expect("read");
        let table = txn.open_table(definition).expect("table");
        table
            .get(key)
            .expect("get")
            .map(|value| serde_json::from_str(value.value()).expect("decode"))
    }

    fn read_pair_bytes(
        db: &Db,
        definition: TableDefinition<(&str, &str), &[u8]>,
        first: &str,
        second: &str,
    ) -> Option<Value> {
        let txn = db.database().begin_read().expect("read");
        let table = txn.open_table(definition).expect("table");
        table
            .get((first, second))
            .expect("get")
            .map(|value| serde_json::from_slice(value.value()).expect("decode"))
    }

    fn epoch_millis() -> Value {
        serde_json::json!({"secs_since_epoch": 0, "nanos_since_epoch": 0})
    }

    /// A pre-cut thread labelled `orchestrator` is renamed to a legacy
    /// label, and every durable row that routes to it moves with it. Left
    /// alone, `team_role: "orchestrator"` would name the project seat: the
    /// fire lands on the orchestrator's slot and the thread's own teardown
    /// never removes the row.
    #[test]
    fn a_legacy_threads_durable_rows_follow_its_rename() {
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

        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "forge",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "work",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": "orchestrator",
                "wake": true,
            }))
            .expect("cron bytes"),
        );
        let gotify_id = uuid::Uuid::new_v4();
        seed_uuid_row(
            &db,
            GOTIFY_SUBS,
            gotify_id,
            &serde_json::to_vec(&serde_json::json!({
                "id": gotify_id,
                "project": "forge",
                "team_role": "orchestrator",
                "applications": [],
                "min_priority": null,
                "created_at": epoch_millis(),
            }))
            .expect("gotify bytes"),
        );
        let slack_id = uuid::Uuid::new_v4();
        seed_uuid_row(
            &db,
            SLACK_SUBS,
            slack_id,
            &serde_json::to_vec(&serde_json::json!({
                "id": slack_id,
                "workspace": "ws",
                "project": "forge",
                "team_role": "orchestrator",
                "target": {"Conversation": {"id": "C1", "name": "chan", "mode": "All"}},
                "created_at": epoch_millis(),
            }))
            .expect("slack bytes"),
        );
        let thread_text = serde_json::to_string(&serde_json::json!({
            "cursor": "100.1",
            "generation": 0,
            "edit_watermark": null,
            "owners": [{"project": "forge", "team_role": "orchestrator"}],
            "participants": [],
            "participating": true,
        }))
        .expect("thread text");
        seed_text_row(&db, SLACK_THREADS, "ws\u{0}C1\u{0}100.1", &thread_text);
        let delivery_key = "ws\u{0}C1\u{0}100.1\u{0}forge\u{0}1orchestrator";
        seed_text_row(&db, SLACK_THREAD_DELIVERIES, delivery_key, "100.5");
        let old_chase = format!("forge\u{0}-\u{0}orchestrator\u{0}Unaccounted\u{0}{:040}", 0);
        seed_bytes(
            &db,
            TASK_CHASES,
            &old_chase,
            &serde_json::to_vec(&serde_json::json!({
                "task_id": null,
                "subject": "orchestrator",
                "project_name": "forge",
                "rung": "Unaccounted",
                "at": epoch_millis(),
            }))
            .expect("chase bytes"),
        );

        let outcome = migrate_reserved_label(&db, &projects()).expect("migration");
        assert_eq!(outcome.renamed.len(), 1, "one thread renamed: {:?}", outcome.renamed);
        let legacy = outcome.renamed[0].new_label.clone();
        assert_eq!(legacy, "orchestrator-legacy-1");

        let cron = read_bytes(&db, CRONS, "cron-1").expect("cron");
        assert_eq!(cron["team_role"], legacy.as_str(), "the cron follows its thread");
        let gotify = read_uuid_bytes(&db, GOTIFY_SUBS, gotify_id).expect("gotify");
        assert_eq!(gotify["team_role"], legacy.as_str(), "the Gotify sub follows its thread");
        let slack = read_uuid_bytes(&db, SLACK_SUBS, slack_id).expect("slack");
        assert_eq!(slack["team_role"], legacy.as_str(), "the Slack sub follows its thread");
        let thread =
            read_text_row(&db, SLACK_THREADS, "ws\u{0}C1\u{0}100.1").expect("slack thread row");
        assert_eq!(
            thread["owners"][0]["team_role"],
            legacy.as_str(),
            "the followed thread's owner follows its thread"
        );
        assert!(
            read_bytes(&db, TASK_CHASES, &old_chase).is_none(),
            "the chase is re-keyed off the seat's subject"
        );
        let new_chase = format!("forge\u{0}-\u{0}{legacy}\u{0}Unaccounted\u{0}{:040}", 0);
        let chase = read_bytes(&db, TASK_CHASES, &new_chase).expect("re-keyed chase");
        assert_eq!(chase["subject"], legacy.as_str());

        assert!(
            read_text_row(&db, SLACK_THREAD_DELIVERIES, delivery_key).is_none(),
            "the delivery high-water row leaves the role the seat now claims"
        );
        let new_delivery_key = format!("ws\u{0}C1\u{0}100.1\u{0}forge\u{0}1{legacy}");
        let delivery = read_text_row(&db, SLACK_THREAD_DELIVERIES, &new_delivery_key)
            .expect("the delivery row follows its thread's role");
        assert_eq!(delivery, serde_json::json!(100.5));

        let seat = read_session(&db, "Busytools", "forge", "orchestrator").expect("seat");
        assert_eq!(seat["session_id"], "s-seat");
        assert!(
            read_session(&db, "Busytools", "forge", &legacy).is_some(),
            "the renamed thread sits under its legacy label",
        );
    }

    /// A thread labelled `orchestrator` whose own session and dynamic rows
    /// were gone before the upgrade still owns tasks, history, handoffs and
    /// reviews. Its history must move to a legacy label, not silently become
    /// the project seat's.
    #[test]
    fn a_table_only_threads_rows_are_not_left_on_the_seat() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-seat"}),
        );
        seed_row(
            &db,
            TASKS,
            "forge\u{0}t-1",
            serde_json::json!({
                "id": "t-1",
                "project_name": "forge",
                "subject": "dead thread's row",
                "status": "pending",
                "owner": {"org": "Busytools", "project": "forge", "label": "orchestrator"},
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
                "owner": {"org": "Busytools", "project": "forge", "label": "orchestrator"},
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
                "to": "pending",
                "at": epoch_millis(),
                "by": {"seat": {"org": "Busytools", "project": "forge", "label": "orchestrator"}},
            }),
        );
        seed_row(
            &db,
            HANDOFFS,
            "Busytools\u{0}forge\u{0}orchestrator\u{0}2026-01-01T00:00:00Z\u{0}s-new",
            serde_json::json!({
                "record": {
                    "slot": {"org": "Busytools", "project": "forge", "label": "orchestrator"},
                    "at": "2026-01-01T00:00:00Z",
                    "to": "s-new",
                },
                "predecessor_reads": [],
            }),
        );
        let review = serde_json::json!([{
            "id": "th-1",
            "anchor": {"path": "a.rs", "line": 1, "side": "new"},
            "comments": [{"author": {"Agent": {"label": "orchestrator"}}, "text": "ok"}],
            "status": "open",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
        }]);
        seed_pair_row(
            &db,
            REVIEW_THREADS,
            "forge",
            "branch",
            serde_json::to_vec(&review).expect("thread bytes").as_slice(),
        );
        seed_pair_row(
            &db,
            REVIEWS,
            "forge",
            "branch",
            serde_json::to_vec(&review).expect("reviews bytes").as_slice(),
        );

        let outcome = migrate_reserved_label(&db, &projects()).expect("migration");
        assert_eq!(
            outcome.renamed.len(),
            1,
            "the table-only thread is renamed: {:?}",
            outcome.renamed
        );
        let legacy = outcome.renamed[0].new_label.clone();
        assert_eq!(legacy, "orchestrator-legacy-1");

        let task = read_bytes(&db, TASKS, "forge\u{0}t-1").expect("task");
        assert_eq!(task["owner"]["label"], legacy.as_str(), "the task follows its dead thread");
        let archived = read_bytes(&db, TASK_ARCHIVE, "forge\u{0}t-2").expect("archive");
        assert_eq!(archived["owner"]["label"], legacy.as_str());
        let history = read_bytes(
            &db,
            TASK_HISTORY,
            "forge\u{0}t-1\u{0}0000000000000000000000000000000000000001",
        )
        .expect("history");
        assert_eq!(history["by"]["seat"]["label"], legacy.as_str());
        let new_handoff =
            format!("Busytools\u{0}forge\u{0}{legacy}\u{0}2026-01-01T00:00:00Z\u{0}s-new");
        let handoff = read_bytes(&db, HANDOFFS, &new_handoff).expect("re-keyed handoff");
        assert_eq!(handoff["record"]["slot"]["label"], legacy.as_str());
        let thread = read_pair_bytes(&db, REVIEW_THREADS, "forge", "branch").expect("thread");
        assert_eq!(thread[0]["comments"][0]["author"]["Agent"]["label"], legacy.as_str());
        let reviews = read_pair_bytes(&db, REVIEWS, "forge", "branch").expect("reviews");
        assert_eq!(reviews[0]["comments"][0]["author"]["Agent"]["label"], legacy.as_str());

        let seat = read_session(&db, "Busytools", "forge", "orchestrator").expect("seat");
        assert_eq!(seat["session_id"], "s-seat", "the seat still names the orchestrator");
    }

    /// A thread with no session or dynamic row anywhere, whose only rows are
    /// the durable `team_role` families and a Slack own-post owner, still
    /// owns its history: every family follows the minted legacy label.
    #[test]
    fn a_table_only_threads_team_role_rows_follow_its_rename() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-seat"}),
        );
        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "forge",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "work",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": "orchestrator",
                "wake": true,
            }))
            .expect("cron bytes"),
        );
        let gotify_id = uuid::Uuid::new_v4();
        seed_uuid_row(
            &db,
            GOTIFY_SUBS,
            gotify_id,
            &serde_json::to_vec(&serde_json::json!({
                "id": gotify_id,
                "project": "forge",
                "team_role": "orchestrator",
                "applications": [],
                "min_priority": null,
                "created_at": epoch_millis(),
            }))
            .expect("gotify bytes"),
        );
        let slack_id = uuid::Uuid::new_v4();
        seed_uuid_row(
            &db,
            SLACK_SUBS,
            slack_id,
            &serde_json::to_vec(&serde_json::json!({
                "id": slack_id,
                "workspace": "ws",
                "project": "forge",
                "team_role": "orchestrator",
                "target": {"Conversation": {"id": "C1", "name": "chan", "mode": "All"}},
                "created_at": epoch_millis(),
            }))
            .expect("slack bytes"),
        );
        let thread_text = serde_json::to_string(&serde_json::json!({
            "cursor": "100.1",
            "generation": 0,
            "edit_watermark": null,
            "owners": [{"project": "forge", "team_role": "orchestrator"}],
            "participants": [],
            "participating": true,
        }))
        .expect("thread text");
        seed_text_row(&db, SLACK_THREADS, "ws\u{0}C1\u{0}100.1", &thread_text);
        seed_bytes(
            &db,
            SLACK_OWN_POST_OWNERS,
            "ws\u{0}C1\u{0}100.9",
            &serde_json::to_vec(&serde_json::json!({
                "project": "forge",
                "team_role": "orchestrator",
            }))
            .expect("own-post bytes"),
        );

        let outcome = migrate_reserved_label(&db, &projects()).expect("migration");
        assert_eq!(
            outcome.renamed.len(),
            1,
            "the table-only thread is renamed: {:?}",
            outcome.renamed
        );
        let legacy = outcome.renamed[0].new_label.clone();
        assert_eq!(legacy, "orchestrator-legacy-1");

        let cron = read_bytes(&db, CRONS, "cron-1").expect("cron");
        assert_eq!(cron["team_role"], legacy.as_str(), "the cron follows its dead thread");
        let gotify = read_uuid_bytes(&db, GOTIFY_SUBS, gotify_id).expect("gotify");
        assert_eq!(gotify["team_role"], legacy.as_str(), "the Gotify sub follows its dead thread");
        let slack = read_uuid_bytes(&db, SLACK_SUBS, slack_id).expect("slack");
        assert_eq!(slack["team_role"], legacy.as_str(), "the Slack sub follows its dead thread");
        let thread =
            read_text_row(&db, SLACK_THREADS, "ws\u{0}C1\u{0}100.1").expect("slack thread row");
        assert_eq!(thread["owners"][0]["team_role"], legacy.as_str());
        let own_post =
            read_bytes(&db, SLACK_OWN_POST_OWNERS, "ws\u{0}C1\u{0}100.9").expect("own post");
        assert_eq!(own_post["team_role"], legacy.as_str());

        let seat = read_session(&db, "Busytools", "forge", "orchestrator").expect("seat");
        assert_eq!(seat["session_id"], "s-seat", "the seat still names the orchestrator");
    }

    /// A thread that survives only as a Slack delivery high-water row still
    /// mints its legacy label and completes: the label names it only in the
    /// re-keyed delivery key, not in any rewritten record value, and the
    /// postcondition must accept that as a mention rather than abort every
    /// boot on a store it can never change.
    #[test]
    fn a_delivery_only_threads_rename_reaches_the_stamp() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-seat"}),
        );
        let old_key = "ws\u{0}C1\u{0}100.1\u{0}forge\u{0}1orchestrator";
        seed_text_row(&db, SLACK_THREAD_DELIVERIES, old_key, "100.5");

        let outcome = migrate_reserved_label(&db, &projects()).expect("migration completes");
        assert_eq!(outcome.renamed.len(), 1, "the delivery-only thread is renamed");
        let legacy = outcome.renamed[0].new_label.clone();
        assert_eq!(legacy, "orchestrator-legacy-1");
        assert!(
            applied_at(&db).expect("read the stamp").is_some(),
            "the migration must commit rather than abort on every boot"
        );
        assert!(read_text_row(&db, SLACK_THREAD_DELIVERIES, old_key).is_none());
        let new_key = format!("ws\u{0}C1\u{0}100.1\u{0}forge\u{0}1{legacy}");
        assert!(
            read_text_row(&db, SLACK_THREAD_DELIVERIES, &new_key).is_some(),
            "the delivery row follows its thread"
        );
    }

    /// A renamed dynamic thread whose minted legacy label a pre-cut legal
    /// thread already holds aborts the migration: the pre-retirement boot
    /// sweep moved dynamic rows onto `sessions` by label, so the rename
    /// would have overwritten that thread's row.
    #[test]
    fn a_renamed_thread_landing_on_a_legal_session_row_aborts() {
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
            "orchestrator-legacy-1",
            serde_json::json!({"session_id": "s-legal"}),
        );
        seed_dynamic(&db, "catalog-key", "orchestrator", serde_json::json!({"charter": "one"}));

        let error = migrate_reserved_label(&db, &projects()).expect_err("the clobber aborts");
        assert!(error.to_string().contains("orchestrator label collision"), "{error}");
        assert!(applied_at(&db).expect("read the stamp").is_none(), "nothing landed");
    }

    /// A rename whose project name is claimed by two seats cannot be
    /// attributed: the rewrite stops rather than pick one.
    #[test]
    fn an_ambiguous_project_name_aborts_the_rewrite() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        let projects = [project("a", "OrgOne", "dup"), project("b", "OrgTwo", "dup")];
        seed_session(&db, "OrgOne", "dup", "orchestrator", serde_json::json!({"session_id": "s1"}));
        seed_session(&db, "OrgTwo", "dup", "orchestrator", serde_json::json!({"session_id": "s2"}));
        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "dup",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "work",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": "orchestrator",
                "wake": true,
            }))
            .expect("cron bytes"),
        );

        let error = migrate_reserved_label(&db, &projects).expect_err("the name is ambiguous");
        assert!(
            error.to_string().contains("claimed by seats with different legacy labels"),
            "{error}"
        );
        assert!(applied_at(&db).expect("read the stamp").is_none(), "nothing landed");
    }

    /// A seat row whose project the pre-scan never resolved has no legacy
    /// label to move to; the rewrite refuses rather than leave the literal
    /// on the project seat.
    #[test]
    fn a_seat_row_with_no_project_mapping_aborts_the_rewrite() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-seat"}),
        );
        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "work",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": "orchestrator",
                "wake": true,
            }))
            .expect("cron bytes"),
        );

        let error = migrate_reserved_label(&db, &projects()).expect_err("no mapping");
        assert!(error.to_string().contains("no renamed thread was found"), "{error}");
        assert!(applied_at(&db).expect("read the stamp").is_none(), "nothing landed");
    }

    /// Every durable family with a residual seat label is a postcondition
    /// failure: a plan that misses one rewrite leaves that family's row
    /// naming the project seat, and the read-back names the table.
    #[test]
    fn a_residual_team_role_fails_the_postcondition() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-seat"}),
        );
        seed_bytes(
            &db,
            CRONS,
            "cron-1",
            &serde_json::to_vec(&serde_json::json!({
                "id": "cron-1",
                "project_name": "forge",
                "kind": {"Recurring": "* * * * *"},
                "prompt": "work",
                "created_at": epoch_millis(),
                "next_fire": epoch_millis(),
                "team_role": "orchestrator",
                "wake": true,
            }))
            .expect("cron bytes"),
        );
        let gotify_id = uuid::Uuid::new_v4();
        seed_uuid_row(
            &db,
            GOTIFY_SUBS,
            gotify_id,
            &serde_json::to_vec(&serde_json::json!({
                "id": gotify_id,
                "project": "forge",
                "team_role": "orchestrator",
                "applications": [],
                "min_priority": null,
                "created_at": epoch_millis(),
            }))
            .expect("gotify bytes"),
        );
        let slack_id = uuid::Uuid::new_v4();
        seed_uuid_row(
            &db,
            SLACK_SUBS,
            slack_id,
            &serde_json::to_vec(&serde_json::json!({
                "id": slack_id,
                "workspace": "ws",
                "project": "forge",
                "team_role": "orchestrator",
                "target": {"Conversation": {"id": "C1", "name": "chan", "mode": "All"}},
                "created_at": epoch_millis(),
            }))
            .expect("slack bytes"),
        );
        let thread_text = serde_json::to_string(&serde_json::json!({
            "cursor": "100.1",
            "generation": 0,
            "edit_watermark": null,
            "owners": [{"project": "forge", "team_role": "orchestrator"}],
            "participants": [],
            "participating": true,
        }))
        .expect("thread text");
        seed_text_row(&db, SLACK_THREADS, "ws\u{0}C1\u{0}100.1", &thread_text);
        seed_bytes(
            &db,
            SLACK_OWN_POST_OWNERS,
            "ws\u{0}C1\u{0}100.9",
            &serde_json::to_vec(&serde_json::json!({
                "project": "forge",
                "team_role": "orchestrator",
            }))
            .expect("own-post bytes"),
        );
        let chase = format!("forge\u{0}-\u{0}orchestrator\u{0}Unaccounted\u{0}{:040}", 0);
        seed_bytes(
            &db,
            TASK_CHASES,
            &chase,
            &serde_json::to_vec(&serde_json::json!({
                "task_id": null,
                "subject": "orchestrator",
                "project_name": "forge",
                "rung": "Unaccounted",
                "at": epoch_millis(),
            }))
            .expect("chase bytes"),
        );

        let snapshot = read_snapshot(&db).expect("snapshot");
        let mut plan = build_plan(&snapshot, &projects()).expect("plan");
        // Every family rewrite dropped, which is the half-written shape the
        // read-back exists to refuse.
        plan.crons.clear();
        plan.gotify.clear();
        plan.slack.clear();
        plan.slack_threads.clear();
        plan.slack_own_post_owners.clear();
        plan.task_chases.clear();

        let error = apply(&db, &plan).expect_err("the residual rows fail the postcondition");
        let text = error.to_string();
        for table in [
            "crons:",
            "subscriptions:",
            "slack_subscriptions:",
            "slack_threads:",
            "slack_own_post_owners:",
            "task_chases:",
        ] {
            assert!(text.contains(table), "{table} missing from: {text}");
        }
        assert!(
            applied_at(&db).expect("read the stamp").is_none(),
            "a failed postcondition must not stamp the migration"
        );
    }

    /// A postcondition the rewritten store cannot meet aborts before the
    /// version stamp: `apply` returns the error with its transaction
    /// uncommitted, so a boot that failed the check changes nothing.
    #[test]
    fn a_failed_postcondition_does_not_stamp_the_migration() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-seat"}),
        );
        let snapshot = read_snapshot(&db).expect("snapshot");
        let mut plan = build_plan(&snapshot, &projects()).expect("plan");
        // The shape a half-written migration would leave: the seat re-key
        // was planned away and a table-only label no row carries remains.
        plan.sessions.clear();
        plan.renamed.push(SeatRename {
            table: "seat_rows",
            project: Some("ghost".to_owned()),
            old_label: sessions::ORCHESTRATOR_LABEL.to_owned(),
            new_label: "orchestrator-legacy-99".to_owned(),
        });

        let error = apply(&db, &plan).expect_err("the postcondition fails");
        assert!(error.to_string().contains("orchestrator-legacy-99"), "{error}");
        assert!(
            applied_at(&db).expect("read the stamp").is_none(),
            "a failed postcondition must not stamp the migration"
        );
    }

    /// An undecodable session row already on the key the project seat is
    /// about to take is moved to its legacy label, not overwritten by the
    /// seat insert.
    #[test]
    fn an_undecodable_orchestrator_row_is_preserved_not_overwritten() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open");
        seed_session(
            &db,
            "Busytools",
            "forge",
            "lead",
            serde_json::json!({"session_id": "s-seat"}),
        );
        {
            let txn = db.database().begin_write().expect("begin");
            {
                let mut table = txn.open_table(SESSIONS).expect("sessions");
                table
                    .insert(("Busytools", "forge", "orchestrator"), b"not a session".as_slice())
                    .expect("insert corrupt row");
            }
            txn.commit().expect("commit");
        }

        let outcome = migrate_reserved_label(&db, &projects()).expect("migration");
        assert_eq!(outcome.skipped, 1, "the corrupt row is reported");
        assert!(
            read_session(&db, "Busytools", "forge", "orchestrator").is_some(),
            "the seat took its key",
        );
        let txn = db.database().begin_read().expect("read");
        let table = txn.open_table(SESSIONS).expect("sessions");
        let preserved = table
            .get(("Busytools", "forge", "orchestrator-legacy-1"))
            .expect("get")
            .expect("the corrupt row was preserved under its legacy label");
        assert_eq!(preserved.value(), b"not a session");
    }
}
