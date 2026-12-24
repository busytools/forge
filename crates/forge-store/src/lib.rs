//! Machine-local embedded database (redb).
//!
//! One redb file per config dir at
//! `<app-support>/stores/<stable-key>.redb` holds that config dir's durable
//! per-machine state. The key is a SHA-256 of the canonicalised config-dir
//! path, so a Rust release cannot move it; the single-instance lock keeps its
//! own digest and is unaffected. redb takes an exclusive file lock on open,
//! so a second opener on the same path fails here rather than corrupting.
//!
//! This wrapper is deliberately general - open plus the raw handle, with
//! one exception: the boot's retirement pass lives here because it spans
//! modules. Table logic otherwise lives per table-owning feature in the
//! submodules: forgotten-ack names ([`ack_named`]), biometric enrolments
//! ([`biometric`]), board-seen stamps ([`board_seen`]), durable crons
//! ([`cron`]) and the schedules their fired prompts came from
//! ([`cron_names`]), installed dictation models ([`dictate_models`]),
//! Gotify subscriptions ([`gotify`]), handoff records ([`handoffs`]),
//! policy notes ([`policy`]), cached model pricing ([`pricing`]), the
//! seat-label rewrite ([`reserved_label`]), review threads ([`review`]),
//! the catalog's per-file thread-tag scans ([`session_tags`]), session
//! identities ([`sessions`]), Slack subscriptions ([`slack`]), installed
//! speaking models ([`speaking_models`]), forge state ([`state`], the
//! account-usage cache), archived tasks ([`task_archive`]), task chases
//! ([`task_chases`]), task history ([`task_history`]), tasks ([`tasks`]),
//! and the usage scan's per-file token summaries ([`token_usage`]).
//!
//! The tables this build retired - the thread table from before threads
//! moved onto [`sessions`], the OpenRouter catalog cache, and the one-row
//! `settings` table a spinner override left behind - are dropped at boot by
//! `drop_retired_tables`. The one remaining boot reader of the thread table
//! is [`reserved_label`]'s two migrations, the one-time first pass and the
//! follow-up that runs until it stamps; they must run before the drop. The
//! other two tables have no reader at all.
//!
//! A fourth table, `plugin_updates`, was retired when the plugin host module
//! was deleted (2026-12-20). It is deliberately left orphaned and unread in
//! existing stores with no boot drop, and its name stays reserved: a future
//! table-owning feature must pick another name rather than reuse it.
//!
//! The model-lifecycle removal retired three more tables - the runtime-pick
//! table and the two result tables the server-side benches wrote - and they
//! have their own migration key and deletion pass
//! (`drop_retired_dictate_tables`), because a store already marked by the
//! first retirement skips a name added to that list.

use std::path::Path;

use anyhow::Context;
use redb::{ReadableTable, ReadableTableMetadata, TableDefinition};

pub mod ack_named;
pub mod biometric;
pub mod board_seen;
pub mod cron;
pub mod cron_names;
pub mod dictate_models;
pub mod gotify;
pub mod handoffs;
pub mod policy;
pub mod pricing;
pub mod reserved_label;
pub mod review;
pub mod session_tags;
pub mod sessions;
pub mod slack;
pub mod speaking_models;
pub mod state;
pub mod task_archive;
pub mod task_chases;
pub mod task_history;
pub mod tasks;
pub mod token_usage;

/// This config dir's store file: `<app_support>/stores/<stable-key>.redb`.
///
/// The key is stable across Rust releases; the single-instance lock keeps its
/// own [`forge_paths::config_dir_hash`], so a new binary never misses a running
/// old process's lock.
pub fn path_for(app_support: &Path, config_dir: &Path) -> std::path::PathBuf {
    app_support
        .join("stores")
        .join(format!("{}.redb", forge_paths::config_dir_store_key(config_dir)))
}

/// Handle to the machine-local redb database.
pub struct Db {
    inner: redb::Database,
    /// Test-only cost observer: how many rows a whole-project history read
    /// has walked, so a test can prove a targeted path does not take that
    /// read. Per-`Db`, so parallel tests cannot see each other's counts.
    #[cfg(any(test, feature = "testing"))]
    project_history_rows: std::sync::atomic::AtomicUsize,
    /// Test-only failure injection: make a park-and-ask write fail, so the
    /// failed path can be driven against a live store.
    #[cfg(any(test, feature = "testing"))]
    fail_park_writes: std::sync::atomic::AtomicBool,
    /// Test-only failure injection inside the park's transaction, after the
    /// row upsert: proves the row cannot land without its ask.
    #[cfg(any(test, feature = "testing"))]
    fail_park_after_upsert: std::sync::atomic::AtomicBool,
}

impl Db {
    /// Open (or create) the database at `path`. Fails if redb cannot
    /// take its exclusive file lock (e.g. a second config dir on the
    /// same machine already holds it).
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let inner = redb::Database::create(path)
            .with_context(|| format!("open redb database at {}", path.display()))?;
        Ok(Self {
            inner,
            #[cfg(any(test, feature = "testing"))]
            project_history_rows: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(any(test, feature = "testing"))]
            fail_park_writes: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            fail_park_after_upsert: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Test-only: make every park-and-ask write fail until switched off.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_park_writes_for_test(&self, fail: bool) {
        self.fail_park_writes.store(fail, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test-only: fail the park's transaction after its row upsert, so the
    /// rollback of the row itself is observable.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_park_after_upsert_for_test(&self, fail: bool) {
        self.fail_park_after_upsert.store(fail, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test-only: rows the whole-project history read has walked on this
    /// database.
    #[cfg(any(test, feature = "testing"))]
    pub fn project_history_rows(&self) -> usize {
        self.project_history_rows.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn database(&self) -> &redb::Database {
        &self.inner
    }

    /// Compact the file in place, reclaiming what a dropped table left
    /// behind. Returns whether it did anything. redb takes `&mut self`,
    /// so the caller needs the handle owned - the boot compacts before it
    /// is wrapped for the rest of the process.
    pub fn compact(&mut self) -> anyhow::Result<bool> {
        self.inner.compact().context("compact redb database")
    }
}

/// The tables this build retired, kept here only as names to drop. **The
/// names stay retired**: a store that has not yet written
/// [`RETIRED_TABLES_MIGRATION`] has any table under them dropped, so a
/// future table-owning feature must pick another name rather than reuse
/// one. A later cut that retires more tables brings its own migration key
/// and deletion pass; this list never grows, because a store already marked
/// would skip a name added to it.
const RETIRED_DYNAMIC_WORKERS: TableDefinition<(&str, &str), &[u8]> =
    TableDefinition::new("dynamic_workers");
const RETIRED_MODEL_CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("model_catalog");
const RETIRED_SETTINGS: TableDefinition<&str, &[u8]> = TableDefinition::new("settings");

/// The `migration_versions` key recording this store's retirement. Its value
/// is [`RETIRED_TABLES_AWAITING_COMPACTION`] while the store still owes the
/// reclaim, and [`RETIRED_TABLES_SETTLED`] once that is recorded. The key is
/// written in the drop's own transaction, so a failed drop is retried on the
/// next boot, and a compaction that never completed is retried until it is.
pub const RETIRED_TABLES_MIGRATION: &str = "retired_store_tables";
pub const RETIRED_TABLES_AWAITING_COMPACTION: &str = "dropped";
/// The episode is over: the tables are gone and nothing is owed.
pub const RETIRED_TABLES_SETTLED: &str = "settled";

/// The version table the stamped one-time migrations share
/// (`reserved_label_v1`, `reserved_label_v2`, `retired_store_tables`,
/// `retired_dictate_tables`); the engine-spelling and seat-state migrations
/// run without a stamp.
pub const MIGRATION_VERSIONS: TableDefinition<&str, &str> =
    TableDefinition::new("migration_versions");

/// What one run of [`drop_retired_tables`] found.
pub enum RetiredTables {
    /// The retirement is done: nothing to do this boot.
    Settled,
    /// The tables are gone and the reclaim was never recorded - the earlier
    /// boot failed or died during the compaction, or the compaction
    /// succeeded and its record write failed. The caller compacts and
    /// records it.
    CompactionOwed,
    /// This boot dropped the tables. Each entry in `tables` is the table's
    /// name and the rows it held before the delete; the count is `None`
    /// when the table could not be opened: a type mismatch or a changed
    /// type definition proves the table existed and this record simply
    /// carries no count, while a storage fault may strike before the lookup
    /// resolves, leaving whether it existed unknown; and
    /// `Some(0)` for an empty table such as the one a fresh store's first
    /// boot creates. `threads` lists the `(project key, label)` keys the
    /// retired thread table held when it could be opened; a table this
    /// build cannot open records no keys, so the record then names none of
    /// the seats it lost. A multimap table under a retired name is not
    /// handled: redb refuses the delete with `TableIsMultimap`, the drop
    /// errors before its marker commit and the next boot retries it.
    Dropped { tables: Vec<(&'static str, Option<u64>)>, threads: Vec<(String, String)> },
}

/// Drop the three tables this build retired: the thread table from before
/// threads moved onto [`sessions`], the OpenRouter catalog cache the
/// deleted catalog machinery left behind, and the one-row `settings` table
/// a spinner override left behind.
///
/// **A pre-retirement store - one written by a build from before these
/// tables were retired - is unsupported, and its rows in them are
/// deliberately lost.** The maintainer retired the tables with no grace
/// window (2026-12-11), and this build copies nothing out of them.
/// `sessions::migrate_from_dynamic_workers` (deleted with the table) used
/// to copy each keyable thread row's charter, kick, resume kick and
/// interactive flag onto its `sessions` row; a thread whose args lived only
/// there comes back without them, and a thread whose only row was in
/// `dynamic_workers` does not come back at all. The drop also clears a
/// dynamic row that held the `reserved_label_v2` follow-up pending, so a
/// later boot can finish rewriting stored `lead` forms in kicks and cron
/// prompts to `orchestrator` if that row was the only reason the pass
/// withheld its stamp.
///
/// **The drop must run after the reserved-label passes.** They are the one
/// remaining boot reader and writer of `dynamic_workers`: the first pass
/// renames its rows for a pre-rename store (`lead` to `orchestrator`), and
/// the follow-up reads and rewrites them whenever its own stamp is absent -
/// on a store whose first pass already ran, and across retries. The drop
/// removes what they read. Run the drop first on a fresh store and it
/// writes the settled marker while the tables are absent; the first pass's
/// postcondition then creates an empty `dynamic_workers` in its own write
/// transaction, and no later boot drops that table because the marker is
/// settled. The other two tables have no reader at all.
///
/// A first pass that refuses the boot never reaches this call. For a
/// pre-retirement store that refusal is deterministic - the collision or
/// unreadable table it names repeats every boot - so the tables wait until
/// the state is repaired by hand or the store is replaced, not merely until
/// "a later boot".
///
/// Returns what this run found; `Dropped` carries each name with its row
/// count (or `None` when the table could not be opened) and, when the
/// retired thread table could be opened, its keys, so the caller's record
/// can tell a real loss from the empty table a fresh store's first boot
/// creates and can name the seats lost in that case. An unopenable table
/// carries no keys, and its `None` count marks the open failure. The record is
/// best-effort diagnostics, not an audit: the
/// caller logs it after this transaction commits, so a crash between the
/// two loses the names of the dropped threads while the drop itself stands.
/// This function does not log or compact: the caller reports
/// the dropped tables, owns every warning, and records a finished
/// compaction with [`mark_retired_tables_compacted`]. The marker holds at
/// awaiting-compaction until that call, so an interrupted or failed
/// compaction is retried on the next boot. A store the marker has already
/// settled is not probed at all.
pub fn drop_retired_tables(db: &Db) -> anyhow::Result<RetiredTables> {
    match marker_state(db, RETIRED_TABLES_MIGRATION)?.as_deref() {
        Some(RETIRED_TABLES_SETTLED) => return Ok(RetiredTables::Settled),
        Some(RETIRED_TABLES_AWAITING_COMPACTION) => return Ok(RetiredTables::CompactionOwed),
        _ => {}
    }
    let (present, threads) = {
        let txn = db.database().begin_read()?;
        let mut present: Vec<(&'static str, Option<u64>)> = Vec::new();
        let mut threads: Vec<(String, String)> = Vec::new();
        match txn.open_table(RETIRED_DYNAMIC_WORKERS) {
            Ok(table) => {
                present.push(("dynamic_workers", Some(table.len()?)));
                // The keys stay readable even when a value will not decode,
                // so the record names every seat the drop destroys.
                for entry in table.iter()? {
                    let (key, _) = entry?;
                    let (project_key, label) = key.value();
                    threads.push((project_key.to_owned(), label.to_owned()));
                }
            }
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(_) => present.push(("dynamic_workers", None)),
        }
        match txn.open_table(RETIRED_MODEL_CATALOG) {
            Ok(table) => present.push(("model_catalog", Some(table.len()?))),
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(_) => present.push(("model_catalog", None)),
        }
        match txn.open_table(RETIRED_SETTINGS) {
            Ok(table) => present.push(("settings", Some(table.len()?))),
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(_) => present.push(("settings", None)),
        }
        (present, threads)
    };
    let txn = db.database().begin_write()?;
    txn.delete_table(RETIRED_DYNAMIC_WORKERS)
        .context("delete the retired dynamic_workers table")?;
    txn.delete_table(RETIRED_MODEL_CATALOG).context("delete the retired model_catalog table")?;
    txn.delete_table(RETIRED_SETTINGS).context("delete the retired settings table")?;
    let marker = if present.is_empty() {
        RETIRED_TABLES_SETTLED
    } else {
        RETIRED_TABLES_AWAITING_COMPACTION
    };
    txn.open_table(MIGRATION_VERSIONS)?.insert(RETIRED_TABLES_MIGRATION, marker)?;
    txn.commit()?;
    if present.is_empty() {
        return Ok(RetiredTables::Settled);
    }
    Ok(RetiredTables::Dropped { tables: present, threads })
}

/// Record that the caller finished compacting after a
/// [`RetiredTables::Dropped`] or [`RetiredTables::CompactionOwed`] run.
/// Until this lands the marker reads awaiting-compaction, so a boot that
/// dies before or during the compaction retries it.
pub fn mark_retired_tables_compacted(db: &Db) -> anyhow::Result<()> {
    let txn = db.database().begin_write()?;
    txn.open_table(MIGRATION_VERSIONS)?.insert(RETIRED_TABLES_MIGRATION, RETIRED_TABLES_SETTLED)?;
    txn.commit()?;
    Ok(())
}

/// The retirement marker's value, or `None` when the store has no marker.
fn marker_state(db: &Db, key: &str) -> anyhow::Result<Option<String>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(MIGRATION_VERSIONS) {
        Ok(table) => table,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(table.get(key)?.map(|value| value.value().to_owned()))
}

/// The tables the model-lifecycle removal retired. **The names stay
/// retired**: a store that has not yet written
/// [`RETIRED_DICTATE_TABLES_MIGRATION`] has any table under them dropped,
/// so a future table-owning feature must pick another name rather than
/// reuse one.
const RETIRED_DICTATE_ACTIVE: TableDefinition<&str, &[u8]> = TableDefinition::new("dictate_active");
const RETIRED_BENCH_RESULTS: TableDefinition<&str, &[u8]> = TableDefinition::new("bench_results");
const RETIRED_SPEAKING_BENCH_RESULTS: TableDefinition<&str, &[u8]> =
    TableDefinition::new("speaking_bench_results");

/// The `migration_versions` key recording this store's dictate-table
/// retirement. Its value is [`RETIRED_DICTATE_TABLES_AWAITING_COMPACTION`]
/// while the store still owes the reclaim, and
/// [`RETIRED_DICTATE_TABLES_SETTLED`] once that is recorded.
pub const RETIRED_DICTATE_TABLES_MIGRATION: &str = "retired_dictate_tables";
pub const RETIRED_DICTATE_TABLES_AWAITING_COMPACTION: &str = "dropped";
pub const RETIRED_DICTATE_TABLES_SETTLED: &str = "settled";

/// What one run of [`drop_retired_dictate_tables`] found.
pub enum RetiredDictateTables {
    /// The retirement is done: nothing to do this boot.
    Settled,
    /// The tables are gone and the reclaim was never recorded - the
    /// caller compacts and records it.
    CompactionOwed,
    /// This boot dropped the tables. Each entry in `tables` is the table's
    /// name and the rows it held before the delete; the count is `None`
    /// when the table could not be opened (a type mismatch or a changed
    /// type definition proves the table existed and this record simply
    /// carries no count). A multimap table under a retired name is not
    /// handled: redb refuses the delete with `TableIsMultimap`, the drop
    /// errors before its marker commit and the next boot retries it.
    Dropped { tables: Vec<(&'static str, Option<u64>)> },
}

/// Drop the three tables the model-lifecycle removal retired: the
/// runtime-pick table (`dictate_active`) and the two result tables the
/// server-side benches wrote (`bench_results` and `speaking_bench_results`).
///
/// Their own migration key and deletion pass, separate from
/// [`drop_retired_tables`], because a store already marked settled by that
/// pass would skip a name added to its list. Nothing reads these tables any
/// more, so the drop copies nothing out.
pub fn drop_retired_dictate_tables(db: &Db) -> anyhow::Result<RetiredDictateTables> {
    match marker_state(db, RETIRED_DICTATE_TABLES_MIGRATION)?.as_deref() {
        Some(RETIRED_DICTATE_TABLES_SETTLED) => {
            return Ok(RetiredDictateTables::Settled);
        }
        Some(RETIRED_DICTATE_TABLES_AWAITING_COMPACTION) => {
            return Ok(RetiredDictateTables::CompactionOwed);
        }
        _ => {}
    }
    let present = {
        let txn = db.database().begin_read()?;
        let mut present: Vec<(&'static str, Option<u64>)> = Vec::new();
        match txn.open_table(RETIRED_DICTATE_ACTIVE) {
            Ok(table) => present.push(("dictate_active", Some(table.len()?))),
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(_) => present.push(("dictate_active", None)),
        }
        match txn.open_table(RETIRED_BENCH_RESULTS) {
            Ok(table) => present.push(("bench_results", Some(table.len()?))),
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(_) => present.push(("bench_results", None)),
        }
        match txn.open_table(RETIRED_SPEAKING_BENCH_RESULTS) {
            Ok(table) => present.push(("speaking_bench_results", Some(table.len()?))),
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(_) => present.push(("speaking_bench_results", None)),
        }
        present
    };
    let txn = db.database().begin_write()?;
    txn.delete_table(RETIRED_DICTATE_ACTIVE).context("delete the retired dictate_active table")?;
    txn.delete_table(RETIRED_BENCH_RESULTS).context("delete the retired bench_results table")?;
    txn.delete_table(RETIRED_SPEAKING_BENCH_RESULTS)
        .context("delete the retired speaking_bench_results table")?;
    let marker = if present.is_empty() {
        RETIRED_DICTATE_TABLES_SETTLED
    } else {
        RETIRED_DICTATE_TABLES_AWAITING_COMPACTION
    };
    txn.open_table(MIGRATION_VERSIONS)?.insert(RETIRED_DICTATE_TABLES_MIGRATION, marker)?;
    txn.commit()?;
    if present.is_empty() {
        return Ok(RetiredDictateTables::Settled);
    }
    Ok(RetiredDictateTables::Dropped { tables: present })
}

/// Record that the caller finished compacting after a
/// [`RetiredDictateTables::Dropped`] or [`RetiredDictateTables::CompactionOwed`]
/// run. Until this lands the marker reads awaiting-compaction, so a boot
/// that dies before or during the compaction retries it.
pub fn mark_retired_dictate_tables_compacted(db: &Db) -> anyhow::Result<()> {
    let txn = db.database().begin_write()?;
    txn.open_table(MIGRATION_VERSIONS)?
        .insert(RETIRED_DICTATE_TABLES_MIGRATION, RETIRED_DICTATE_TABLES_SETTLED)?;
    txn.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// Called directly on a fresh store, the drop finds nothing, creates
    /// none of the retired tables, and records the settlement, so every later
    /// run is a no-op and a table a future table-owning feature creates
    /// under a retired name is left alone. (A fresh store's first *boot*
    /// differs: the reserved-label postcondition creates an empty
    /// `dynamic_workers` table, which that boot drops with a zero row count.)
    #[test]
    fn a_fresh_store_drops_nothing_and_the_marker_stops_later_runs() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        assert!(
            matches!(drop_retired_tables(&db).expect("drop a fresh store"), RetiredTables::Settled),
            "a store that never carried the tables drops nothing",
        );
        {
            let txn = db.database().begin_read().expect("read");
            for (name, opened) in [
                ("settings", txn.open_table(RETIRED_SETTINGS).err()),
                ("model_catalog", txn.open_table(RETIRED_MODEL_CATALOG).err()),
                ("dynamic_workers", txn.open_table(RETIRED_DYNAMIC_WORKERS).err()),
            ] {
                assert!(
                    matches!(opened, Some(redb::TableError::TableDoesNotExist(_))),
                    "the run must not create `{name}`: {opened:?}",
                );
            }
        }

        {
            let txn = db.database().begin_write().expect("begin");
            txn.open_table(RETIRED_SETTINGS)
                .expect("create a table under a retired name")
                .insert("spinner", b"braille".as_slice())
                .expect("insert");
            txn.commit().expect("commit");
        }
        assert!(
            matches!(drop_retired_tables(&db).expect("second run"), RetiredTables::Settled),
            "the marker makes a later run a no-op",
        );
        let txn = db.database().begin_read().expect("read");
        assert!(
            txn.open_table(RETIRED_SETTINGS).is_ok(),
            "a table created after the marker survives",
        );
    }

    /// The drop reports each table it removed with the rows it held and the
    /// thread keys it destroyed, so the boot's record separates a real
    /// pre-retirement loss from an empty table and can name the seats lost,
    /// and redb deletes by name: a table written under another key and
    /// value type still goes, with no count.
    #[test]
    fn the_drop_reports_row_counts_and_deletes_by_name() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        {
            let txn = db.database().begin_write().expect("begin");
            {
                let mut dynamic = txn.open_table(RETIRED_DYNAMIC_WORKERS).expect("thread table");
                dynamic.insert(("proj-a", "steward"), b"one".as_slice()).expect("insert");
                dynamic.insert(("proj-b", "tester"), b"two".as_slice()).expect("insert");
            }
            txn.open_table(RETIRED_SETTINGS)
                .expect("settings table")
                .insert("spinner", b"braille".as_slice())
                .expect("insert");
            txn.open_table(redb::TableDefinition::<&str, u64>::new("model_catalog"))
                .expect("catalog under another value type")
                .insert("endpoint", 1)
                .expect("insert");
            txn.commit().expect("commit");
        }

        let RetiredTables::Dropped { tables, threads } = drop_retired_tables(&db).expect("drop")
        else {
            panic!("a store carrying the tables reports the drop");
        };
        assert_eq!(
            tables,
            vec![("dynamic_workers", Some(2)), ("model_catalog", None), ("settings", Some(1))],
            "each table reports the rows it held; another key type has no count",
        );
        assert_eq!(
            threads,
            vec![
                ("proj-a".to_owned(), "steward".to_owned()),
                ("proj-b".to_owned(), "tester".to_owned())
            ],
            "the thread table's keys are recorded, so the lost seats can be named",
        );
        let txn = db.database().begin_read().expect("read");
        for (name, opened) in [
            ("dynamic_workers", txn.open_table(RETIRED_DYNAMIC_WORKERS).err()),
            ("model_catalog", txn.open_table(RETIRED_MODEL_CATALOG).err()),
            ("settings", txn.open_table(RETIRED_SETTINGS).err()),
        ] {
            assert!(
                matches!(opened, Some(redb::TableError::TableDoesNotExist(_))),
                "`{name}` is gone: {opened:?}",
            );
        }
    }

    /// A boot that dies before or during the compaction retries it: the
    /// marker stays awaiting until the reclaim is recorded, a second run
    /// reports the debt, and recording it settles the store.
    #[test]
    fn an_unrecorded_compaction_is_reported_and_retried_until_recorded() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        {
            let txn = db.database().begin_write().expect("begin");
            txn.open_table(RETIRED_SETTINGS)
                .expect("settings table")
                .insert("spinner", b"braille".as_slice())
                .expect("insert");
            txn.commit().expect("commit");
        }
        assert!(matches!(drop_retired_tables(&db).expect("drop"), RetiredTables::Dropped { .. }));
        assert!(
            matches!(drop_retired_tables(&db).expect("second boot"), RetiredTables::CompactionOwed),
            "a drop whose compaction was never recorded reports the debt",
        );
        mark_retired_tables_compacted(&db).expect("record the compaction");
        assert!(matches!(drop_retired_tables(&db).expect("third boot"), RetiredTables::Settled));
    }

    /// A thread table this build cannot open is recorded with no count and
    /// no keys - the `None` the caller's record explains - while the table
    /// is still dropped by name. Treating it as `Some(0)` would misstate a
    /// real loss as an empty table.
    #[test]
    fn an_unopenable_thread_table_records_no_count_and_no_keys() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        {
            let txn = db.database().begin_write().expect("begin");
            txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("dynamic_workers"))
                .expect("plant a table under another key type")
                .insert("not-a-seat-key", b"not a thread".as_slice())
                .expect("insert");
            txn.commit().expect("commit");
        }

        let RetiredTables::Dropped { tables, threads } = drop_retired_tables(&db).expect("drop")
        else {
            panic!("a store carrying the table reports the drop");
        };
        assert_eq!(tables, vec![("dynamic_workers", None)], "an unopenable table carries no count");
        assert!(threads.is_empty(), "and no thread keys");
        let txn = db.database().begin_read().expect("read");
        assert!(
            matches!(
                txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("dynamic_workers")).err(),
                Some(redb::TableError::TableDoesNotExist(_))
            ),
            "the unopenable table is still dropped by name",
        );
    }

    /// A fresh store carried none of the model-lifecycle tables, so its
    /// first drop settles them without creating any, and the marker makes
    /// every later run a no-op - a table a future table-owning feature creates
    /// under a retired name is left alone.
    #[test]
    fn a_fresh_store_settles_the_retired_dictate_tables_and_the_marker_stops_later_runs() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");

        assert!(
            matches!(
                drop_retired_dictate_tables(&db).expect("drop a fresh store"),
                RetiredDictateTables::Settled
            ),
            "a store that never carried the tables drops nothing",
        );
        {
            let txn = db.database().begin_read().expect("read");
            for (name, opened) in [
                ("dictate_active", txn.open_table(RETIRED_DICTATE_ACTIVE).err()),
                ("bench_results", txn.open_table(RETIRED_BENCH_RESULTS).err()),
                ("speaking_bench_results", txn.open_table(RETIRED_SPEAKING_BENCH_RESULTS).err()),
            ] {
                assert!(
                    matches!(opened, Some(redb::TableError::TableDoesNotExist(_))),
                    "the run must not create `{name}`: {opened:?}",
                );
            }
        }

        {
            let txn = db.database().begin_write().expect("begin");
            txn.open_table(RETIRED_BENCH_RESULTS)
                .expect("create a table under a retired name")
                .insert("later", b"row".as_slice())
                .expect("insert");
            txn.commit().expect("commit");
        }
        assert!(
            matches!(
                drop_retired_dictate_tables(&db).expect("second run"),
                RetiredDictateTables::Settled
            ),
            "the marker makes a later run a no-op",
        );
        let txn = db.database().begin_read().expect("read");
        assert!(
            txn.open_table(RETIRED_BENCH_RESULTS).is_ok(),
            "a table created after the marker survives",
        );
    }

    /// The drop reports each table it removed with the rows it held, and
    /// redb deletes by name: a table written under another value type
    /// still goes, with no count.
    #[test]
    fn the_dictate_table_drop_reports_row_counts_and_deletes_by_name() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        {
            let txn = db.database().begin_write().expect("begin");
            {
                let mut active = txn.open_table(RETIRED_DICTATE_ACTIVE).expect("pick table");
                active.insert("transcribing", b"one".as_slice()).expect("insert");
                active.insert("normalization", b"two".as_slice()).expect("insert");
            }
            txn.open_table(RETIRED_BENCH_RESULTS)
                .expect("results table")
                .insert("asr|consensus|aaaa", b"result".as_slice())
                .expect("insert");
            txn.open_table(redb::TableDefinition::<&str, u64>::new("speaking_bench_results"))
                .expect("speaking results under another value type")
                .insert("row", 1)
                .expect("insert");
            txn.commit().expect("commit");
        }

        let RetiredDictateTables::Dropped { tables } =
            drop_retired_dictate_tables(&db).expect("drop")
        else {
            panic!("a store carrying the tables reports the drop");
        };
        assert_eq!(
            tables,
            vec![
                ("dictate_active", Some(2)),
                ("bench_results", Some(1)),
                ("speaking_bench_results", None),
            ],
            "each table reports the rows it held; another value type has no count",
        );
        let txn = db.database().begin_read().expect("read");
        for (name, opened) in [
            ("dictate_active", txn.open_table(RETIRED_DICTATE_ACTIVE).err()),
            ("bench_results", txn.open_table(RETIRED_BENCH_RESULTS).err()),
            ("speaking_bench_results", txn.open_table(RETIRED_SPEAKING_BENCH_RESULTS).err()),
        ] {
            assert!(
                matches!(opened, Some(redb::TableError::TableDoesNotExist(_))),
                "`{name}` is gone: {opened:?}",
            );
        }
    }

    /// A boot that dies before or during the compaction retries it: the
    /// marker stays awaiting until the reclaim is recorded, a second run
    /// reports the debt, and recording it settles the store.
    #[test]
    fn an_unrecorded_dictate_compaction_is_reported_and_retried_until_recorded() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        {
            let txn = db.database().begin_write().expect("begin");
            txn.open_table(RETIRED_DICTATE_ACTIVE)
                .expect("pick table")
                .insert("transcribing", b"one".as_slice())
                .expect("insert");
            txn.commit().expect("commit");
        }
        assert!(matches!(
            drop_retired_dictate_tables(&db).expect("drop"),
            RetiredDictateTables::Dropped { .. }
        ));
        assert!(
            matches!(
                drop_retired_dictate_tables(&db).expect("second boot"),
                RetiredDictateTables::CompactionOwed
            ),
            "a drop whose compaction was never recorded reports the debt",
        );
        mark_retired_dictate_tables_compacted(&db).expect("record the compaction");
        assert!(matches!(
            drop_retired_dictate_tables(&db).expect("third boot"),
            RetiredDictateTables::Settled
        ));
    }

    /// A store the first retirement already settled still drops the
    /// model-lifecycle tables: the second pass has its own key, so the older
    /// settlement cannot skip them. Both marker keys stand after it.
    #[test]
    fn a_store_settled_by_the_older_pass_still_drops_the_retired_dictate_tables() {
        let dir = tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("db.redb")).expect("open db");
        {
            let txn = db.database().begin_write().expect("begin");
            {
                let mut active = txn.open_table(RETIRED_DICTATE_ACTIVE).expect("pick table");
                active.insert("transcribing", b"one".as_slice()).expect("insert");
                active.insert("normalization", b"two".as_slice()).expect("insert");
            }
            txn.open_table(RETIRED_BENCH_RESULTS)
                .expect("results table")
                .insert("asr|consensus|aaaa", b"result".as_slice())
                .expect("insert");
            txn.open_table(RETIRED_SPEAKING_BENCH_RESULTS)
                .expect("speaking results table")
                .insert("row", b"result".as_slice())
                .expect("insert");
            txn.open_table(MIGRATION_VERSIONS)
                .expect("version table")
                .insert(RETIRED_TABLES_MIGRATION, RETIRED_TABLES_SETTLED)
                .expect("mark the older pass settled");
            txn.commit().expect("commit");
        }

        let RetiredDictateTables::Dropped { tables } =
            drop_retired_dictate_tables(&db).expect("drop")
        else {
            panic!("the older pass's marker must not skip the dictate drop");
        };
        assert_eq!(
            tables,
            vec![
                ("dictate_active", Some(2)),
                ("bench_results", Some(1)),
                ("speaking_bench_results", Some(1)),
            ],
        );
        let txn = db.database().begin_read().expect("read");
        for (name, opened) in [
            ("dictate_active", txn.open_table(RETIRED_DICTATE_ACTIVE).err()),
            ("bench_results", txn.open_table(RETIRED_BENCH_RESULTS).err()),
            ("speaking_bench_results", txn.open_table(RETIRED_SPEAKING_BENCH_RESULTS).err()),
        ] {
            assert!(
                matches!(opened, Some(redb::TableError::TableDoesNotExist(_))),
                "`{name}` is gone: {opened:?}",
            );
        }
        let markers = txn.open_table(MIGRATION_VERSIONS).expect("version table");
        assert_eq!(
            markers
                .get(RETIRED_TABLES_MIGRATION)
                .expect("read")
                .map(|value| value.value().to_owned()),
            Some(RETIRED_TABLES_SETTLED.to_owned()),
            "the older pass's marker stays settled",
        );
        assert_eq!(
            markers
                .get(RETIRED_DICTATE_TABLES_MIGRATION)
                .expect("read")
                .map(|value| value.value().to_owned()),
            Some(RETIRED_DICTATE_TABLES_AWAITING_COMPACTION.to_owned()),
            "the dictate pass records its own awaiting-compaction marker",
        );
    }
}
