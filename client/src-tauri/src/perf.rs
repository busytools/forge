//! The client's perf log: the frame records the page measures, written
//! beside the shell's own log.
//!
//! The page owns the measurement (`client/src/perf.ts`); this is only the
//! write, because a webview has no file to append to. Records arrive as one
//! typed batch over the invoke surface and leave as one JSON line each,
//! under a size cap that rolls to a single `.1` - the log is read after the
//! fact, and the newest window is what a reader wants.
//!
//! A write that fails is answered, never thrown: the page's sink swallows it
//! by design, and this side logs the reason so the failure is not silent.

#![allow(
    clippy::needless_pass_by_value,
    reason = "tauri's IPC macro hands every command argument by value; a reference is not a \
              CommandArg"
)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tauri::Manager as _;

/// The record schema, shared with the page that writes the same lines.
const SCHEMA: &str = "forge-perf/v1";

/// One append at a time.
///
/// **`client_perf` is an async command, so two batches can be in flight at
/// once**, and a file write is several syscalls: two appends interleaving put
/// two records on one line and a blank line after it. The guard covers
/// the roll as well as the write, which is a rename.
static APPEND: Mutex<()> = Mutex::new(());

fn append_guard() -> MutexGuard<'static, ()> {
    match APPEND.lock() {
        Ok(guard) => guard,
        // **A panic in one append is not the file's fault**, and poisoning
        // every later batch would be a silent loss. The guard holds no state.
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Where the perf log sits beside the shell's own `forge.log`.
const PERF_LOG_NAME: &str = "forge-perf.log";

/// The size one file may reach before it rolls to `.1`.
const MAX_BYTES: u64 = 10 * 1024 * 1024;

/// One record as the page serialises it (`client/src/perf.ts`).
///
/// Every field past the identity is optional because the kinds differ: a
/// frame carries `ms` and its counter, a long task a `name`, a summary the
/// window's counts. Unknown fields are tolerated, so a page that learns a
/// field reaches a shell that predates it rather than being refused.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct ClientPerfRecord {
    pub schema: String,
    pub kind: String,
    pub run_id: String,
    pub ts_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<f64>,
    /// Which terminal state completed a seat's open, on a `drawn` record.
    ///
    /// A plain string rather than an enum: a page that learns a fifth state
    /// must reach this shell, and a strict set would refuse the whole batch
    /// over one unknown word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The subject a subscribe or snapshot record measured: `home`, `board`,
    /// `usage`, or `session` for a seat (whose `session` field names it).
    ///
    /// The page's perf writer stamps it so a whole read can be attributed to
    /// the subject it read - the poll-on-frame loop was invisible because a
    /// string subject logged no name at all (#3063). This struct is the
    /// boundary: a field it does not name is parsed away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Why the page asked for a whole read or what pushed the frame, on a
    /// `subscribe` or `snapshot`: `open`, `read`, `refresh`, `reread`,
    /// `resubscribe`, `shell` for a read the shell asked on its own, `more`
    /// for a `page` frame - a conversation's history answer, which the
    /// server builds only for a `more` ask - or `settled` for a
    /// `settled_turns` delta, a turn end's pushed rows that spend no ask. A
    /// `snapshot` with no page ask outstanding reads `unsolicited`.
    ///
    /// **This is the field that answers "who asked"** (row aa9ff6bf): a
    /// window that parsed 71 whole seat records in 70 minutes could say how
    /// big each was and nothing about its cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    /// A `snapshot`'s origin: `wire` for a frame forwarded from the server,
    /// `handoff` for the shell's own stored-record catch-up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// The framed message's own kind, on a `snapshot` record: `snapshot` for a
    /// whole record, `page` for a bounded history page (a `more` answer),
    /// `patch` for a seat patch, `settled_turns` for a turn end's pushed
    /// rows.
    ///
    /// **Every framed message with a subject used to read `snapshot`**, which
    /// made a trimmed seat's ~1 MB page re-fetch indistinguishable from a
    /// whole read (row 193d9eac).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_kind: Option<String>,
    /// What the column measured at a `drawn` mark: the list's own
    /// scroll numbers, the turns it rendered against those with a box, and
    /// whether the foot's pin refused itself on an undrawn newest row. Absent
    /// on every other kind, and on a mark that draws no rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_top: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows_visible: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_refused: Option<bool>,
    /// A scroll move's own read (#2802): where the column came from and
    /// landed, the content and room it moved against, and the flags that say
    /// whether the hand or the layout moved it. Absent on every other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shrank: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rose: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foot: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aimed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_owed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<bool>,
    /// The Web Worker heartbeat spanning a slow frame (#2374): how many
    /// ticks arrived, the WORST lateness among them, when the last one
    /// landed, and the tick interval those are read against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_beats: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_max_late_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_since_beat_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_expected_beats: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_tick_ms: Option<u64>,
    /// Whether a Web Worker heartbeat is running: on `run_started`, that the
    /// page has one at all; a `heartbeat` record with false says it failed
    /// to load and the beat fields are absent from then on (#2374).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ms: Option<f64>,
    /// #2513's own marks: the click/subscribe/snapshot records and the
    /// connection window's counters. A field this struct does not know is
    /// parsed away before the write, so each one must be named here to reach
    /// the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declare: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_click_ms: Option<f64>,
    /// The desktop shell's own queue-and-write time for a `subscribe` (#2513).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_waited_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chars: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscribes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_chars: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscribe_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_chars_per_s: Option<f64>,
    /// A browser mark's page: the profile it belongs to and the tab's own
    /// number. **The pair is what a gesture and the frame that answers it
    /// are paired by** (#2645).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<u16>,
    /// A `paint`: the frame's own sequence on its tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u32>,
    /// A page `dictate` record: the transition the received frame announced,
    /// the take's own number, and the phase the record's take showed before
    /// the frame. **`before` is the field that says which frame cleared a
    /// take's row too early**, so each one is named here or parsed away
    /// before the write. The take's seat rides the log's own `session` key,
    /// which this struct already names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Whether a `frame`, `tick`, `summary` or `quiet` overlapped a period
    /// the page could not be watched, or a period the window was not focused
    /// (#2569).
    ///
    /// A hidden window, a locked screen (which the desktop reports as a lost
    /// focus) and an unfocused window all stop the frame loop, so the gap is
    /// a gate rather than a blocked thread. The page measures it when the
    /// span is timed, because a deferred write can outlast the period it
    /// describes. A field this struct does not name is parsed away before
    /// the write, so it has to be here to reach the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    /// A `chat` record: one line of the conversation column's own window
    /// machinery, named by `what`.
    ///
    /// **`what: "walk"`** carries the turn it walked toward (`target`), how
    /// many walk steps it has asked (`step`, this step included; a standing
    /// cut's pay asks a page but spends no step), and - on
    /// the closing line only - why it stopped (`stopped`: `reached`, `end`,
    /// `limit`, `cut`, `replaced`, `lost` or `retarget`). **`what: "trim"`**
    /// carries the held window's bytes before the cut (`bytes`), how many
    /// rows it dropped (`dropped`), and whether THIS trim cut inside the
    /// newest page and armed the cut (`page_cut`). A trim that only drops
    /// older runs writes `false` even while an earlier trim's cut still
    /// stands. The pair is what the
    /// 2026-12-06 foot storm is read from: a walk feeding a window that
    /// keeps trimming it. A field this struct does not name is parsed away
    /// before the write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_cut: Option<bool>,
}

/// Every field the kinds do not fill, for a record built here rather than
/// parsed from the page.
fn bare(kind: &str, run: &str, ts_ms: u64) -> ClientPerfRecord {
    ClientPerfRecord {
        schema: SCHEMA.to_owned(),
        kind: kind.to_owned(),
        run_id: run.to_owned(),
        ts_ms,
        ..ClientPerfRecord::default()
    }
}

/// One gesture's mark, as it leaves the shell (#2645).
fn browser_input_record(
    name: &str,
    profile: Option<&str>,
    tab: u16,
    run: &str,
    ts_ms: u64,
) -> ClientPerfRecord {
    ClientPerfRecord {
        name: Some(name.to_owned()),
        profile: profile.map(str::to_owned),
        tab: Some(tab),
        surface: Some("browser".to_owned()),
        ..bare("input", run, ts_ms)
    }
}

/// One frame's mark, where it is handed to the layer that draws it (#2645).
fn browser_paint_record(
    profile: Option<&str>,
    tab: u16,
    seq: u32,
    run: &str,
    ts_ms: u64,
) -> ClientPerfRecord {
    ClientPerfRecord {
        profile: profile.map(str::to_owned),
        tab: Some(tab),
        seq: Some(seq),
        surface: Some("browser".to_owned()),
        ..bare("paint", run, ts_ms)
    }
}

/// Whether this frame is the round trip a gesture is waiting on: **the first
/// frame on the gesture's own tab, and only that one** (#2645).
pub(crate) fn paint_owed(awaiting: &mut Option<u16>, tab: u16) -> bool {
    if *awaiting != Some(tab) {
        return false;
    }
    *awaiting = None;
    true
}

/// The page run the shell's own browser marks belong to.
///
/// **The page's `run_started` is the only line that names it**, and it is
/// what groups a mark with the frames measured against it; before one has
/// arrived the marks read as the shell's own run.
static PAGE_RUN: Mutex<Option<String>> = Mutex::new(None);

fn page_run() -> String {
    PAGE_RUN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| "shell".to_owned())
}

fn now_ms() -> u64 {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    u64::try_from(millis).unwrap_or_default()
}

/// One gesture's mark into the perf log, off the thread that sent it.
///
/// **The shell's own measurement**: the desktop overlay's gestures never pass
/// through the page that writes the rest, so a round trip has no other end
/// (#2645).
pub(crate) fn note_browser_input(
    app: &tauri::AppHandle,
    name: &str,
    profile: Option<&str>,
    tab: u16,
) {
    write(app, browser_input_record(name, profile, tab, &page_run(), now_ms()));
}

/// One frame's mark into the perf log, where it is handed to the drawing layer.
pub(crate) fn note_browser_paint(
    app: &tauri::AppHandle,
    profile: Option<&str>,
    tab: u16,
    seq: u32,
) {
    write(app, browser_paint_record(profile, tab, seq, &page_run(), now_ms()));
}

/// Append one record off the caller's thread: a gesture's path and the
/// socket's frame reader must not do file IO themselves.
fn write(app: &tauri::AppHandle, record: ClientPerfRecord) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Ok(dir) = app.path().app_log_dir() else { return };
        if let Err(why) = append(&dir, &[record], MAX_BYTES) {
            tauri_plugin_log::log::warn!("perf write failed: {why}");
        }
    });
}

/// One batch of the page's records into the perf log.
///
/// The page sends records as it finishes them (a slow frame, a summary, a
/// long task), so a batch is usually one line; the batch shape is what
/// keeps the boundary one call rather than one per kind.
///
/// **`async`, though the body is sync**: a sync command runs on the main
/// thread, and these appends are file IO on the path the log measures.
#[tauri::command(async)]
pub fn client_perf(app: tauri::AppHandle, records: Vec<ClientPerfRecord>) -> Result<(), String> {
    // **The page's run line is the only place its id is said.** The shell's
    // own browser marks join that run, so a reader pairs them with the
    // records measured against them.
    if let Some(started) = records.iter().find(|record| record.kind == "run_started") {
        *PAGE_RUN.lock().unwrap_or_else(PoisonError::into_inner) = Some(started.run_id.clone());
    }
    let dir = app.path().app_log_dir().map_err(|err| err.to_string())?;
    append(&dir, &records, MAX_BYTES).map_err(|err| {
        tauri_plugin_log::log::warn!("perf write failed: {err}");
        err.to_string()
    })
}

/// The write itself, over a directory a test can hand it.
fn append(dir: &Path, records: &[ClientPerfRecord], max_bytes: u64) -> std::io::Result<()> {
    let _guard = append_guard();
    std::fs::create_dir_all(dir)?;
    let path = dir.join(PERF_LOG_NAME);
    let current = std::fs::metadata(&path).map_or(0, |meta| meta.len());
    if current >= max_bytes {
        let rolled = rolled_path(dir);
        let _ = std::fs::remove_file(&rolled);
        std::fs::rename(&path, &rolled)?;
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    // **One buffer for the batch and one write**, so a record's line and its
    // newline can never be parted by another append: a `writeln!` writes the
    // two separately, which is how they came apart.
    let mut batch = String::new();
    for record in records {
        batch.push_str(&serde_json::to_string(record).map_err(std::io::Error::other)?);
        batch.push('\n');
    }
    file.write_all(batch.as_bytes())?;
    Ok(())
}

fn rolled_path(dir: &Path) -> PathBuf {
    dir.join(format!("{PERF_LOG_NAME}.1"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(kind: &str) -> ClientPerfRecord {
        ClientPerfRecord {
            schema: "forge-perf/v1".to_owned(),
            kind: kind.to_owned(),
            run_id: "run-1".to_owned(),
            ts_ms: 12,
            frame: Some(3),
            ms: Some(120.0),
            surface: Some("session".to_owned()),
            session: Some("forge/orchestrator".to_owned()),
            ..ClientPerfRecord::default()
        }
    }

    /// **A page field the struct does not name is parsed away before the
    /// write** (#2569), so the slow frame's visibility has to be a named
    /// field to survive the desktop's own write. Read from a page-shaped
    /// line, the flag must come out with the record on the other side.
    #[test]
    fn a_slow_frames_hidden_flag_survives_the_page_shape() {
        let line = r#"{"schema":"forge-perf/v1","kind":"frame","run_id":"run-1","ts_ms":12,
            "frame":3,"ms":21000.0,"hidden":true,"worker_beats":20,
            "surface":"session","session":"forge/orchestrator"}"#
            .replace('\n', "");
        let held: ClientPerfRecord = serde_json::from_str(&line).expect("the page's line parses");
        assert_eq!(held.hidden, Some(true), "hidden was parsed away before the write");
        let written = serde_json::to_string(&held).expect("the record serialises");
        assert!(written.contains("\"hidden\":true"), "the write carries it: {written}");
    }

    /// **Two batches in flight at once must not share a line.**
    /// `client_perf` is an async command, so two appends can run together, and
    /// a `writeln!` on a file is several writes: two of them interleaving put
    /// two records on one line with a blank line after it, and a reader of the
    /// log parsed neither.
    #[test]
    fn two_batches_in_flight_land_as_whole_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let writers = 8;
        let per_writer = 40;
        std::thread::scope(|scope| {
            for _ in 0..writers {
                let dir = dir.path();
                scope.spawn(move || {
                    for _ in 0..per_writer {
                        append(dir, &[record("frame")], MAX_BYTES).expect("append");
                    }
                });
            }
        });

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        // **Every line, blank ones included**: a parted pair leaves a blank
        // line behind it, and a filter for empties would miss exactly that.
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), writers * per_writer, "one line per record: {text}");
        for line in &lines {
            serde_json::from_str::<serde_json::Value>(line).expect("every line parses whole");
        }
    }

    /// **The guard's real job is the roll.** A cap of one byte rolls on every
    /// append, and the roll is `metadata` then `remove_file` then `rename`:
    /// without the lock two threads both find the file at the cap, both
    /// rename, and the loser's append fails on the file the other took. The
    /// write half alone cannot fail this way - a whole batch in one
    /// `write_all` keeps its lines together - so this is the property the
    /// mutex exists for.
    #[test]
    fn two_batches_in_flight_do_not_race_the_roll() {
        let dir = tempfile::tempdir().expect("tempdir");
        let writers = 8;
        let per_writer = 40;
        let failures = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..writers {
                let dir = dir.path();
                let failures = &failures;
                scope.spawn(move || {
                    for _ in 0..per_writer {
                        if let Err(why) = append(dir, &[record("frame")], 1) {
                            failures.lock().expect("count").push(why.to_string());
                        }
                    }
                });
            }
        });
        let failures = failures.into_inner().expect("count");
        assert!(failures.is_empty(), "every append rolled without losing a batch: {failures:?}");
    }

    #[test]
    fn the_batch_lands_as_one_json_line_each() {
        let dir = tempfile::tempdir().expect("tempdir");
        append(dir.path(), &[record("run_started"), record("frame")], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one line per record: {text}");
        let parsed: serde_json::Value = serde_json::from_str(lines[1]).expect("a JSON line");
        assert_eq!(parsed["kind"], "frame");
        assert_eq!(parsed["ms"], 120.0);
        assert_eq!(parsed["session"], "forge/orchestrator");
        assert_eq!(parsed["schema"], "forge-perf/v1");
    }

    /// A page that learns a field must reach this shell, not be refused by
    /// it: the boundary narrows once, and this is not that narrowing.
    #[test]
    fn an_unknown_field_from_a_newer_page_is_tolerated() {
        let line =
            r#"{"schema":"forge-perf/v1","kind":"frame","run_id":"r","ts_ms":1,"invented":true}"#;
        let parsed: ClientPerfRecord =
            serde_json::from_str(line).expect("a new field is tolerated");
        assert_eq!(parsed.kind, "frame");
        assert!(parsed.ms.is_none(), "an absent optional is absence, not zero");
    }

    /// **The state a drawn mark carries survives the write.** The page marks
    /// which terminal state completed a seat's open, and this struct is what
    /// re-serialises it: a field the struct does not know is parsed away and
    /// never reaches the log, so the round trip is the property that matters,
    /// not the parse.
    #[test]
    fn the_state_a_drawn_mark_carries_survives_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut mark = record("drawn");
        mark.state = Some("waking".to_owned());
        append(dir.path(), &[mark], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let parsed: serde_json::Value = serde_json::from_str(text.trim()).expect("a JSON line");
        assert_eq!(
            parsed["state"], "waking",
            "the shell must write the state the page marked: {text}",
        );
    }

    /// **The subject a whole read was made for survives the write.** A record
    /// this struct does not name is parsed away before the log, which is how
    /// the home and board read loop stayed invisible (#3063, #3074).
    #[test]
    fn the_subject_a_subscribe_names_survives_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut subscribe = record("subscribe");
        subscribe.subject = Some("home".to_owned());
        append(dir.path(), &[subscribe], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let parsed: serde_json::Value = serde_json::from_str(text.trim()).expect("a JSON line");
        assert_eq!(
            parsed["subject"], "home",
            "the shell must write the subject the page named: {text}",
        );
    }

    /// **The ask behind a whole read survives the write** (row aa9ff6bf).
    /// The page names why it asked and whether a snapshot came over the wire
    /// or was the shell's own hand-off; this struct is the boundary, so a
    /// field it does not name would leave the installed desktop log - the
    /// one that produced the evidence - without either.
    #[test]
    fn the_ask_behind_a_whole_read_survives_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut snapshot = record("snapshot");
        snapshot.subject = Some("session".to_owned());
        snapshot.ask = Some("reread".to_owned());
        snapshot.via = Some("handoff".to_owned());
        snapshot.frame_kind = Some("page".to_owned());
        append(dir.path(), &[snapshot], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let parsed: serde_json::Value = serde_json::from_str(text.trim()).expect("a JSON line");
        let asked = format!("the shell must write why the page asked: {text}");
        let origin = format!("the shell must write a frame's origin: {text}");
        let kind = format!("the shell must write the frame's kind: {text}");
        assert_eq!(parsed["ask"], "reread", "{asked}");
        assert_eq!(parsed["via"], "handoff", "{origin}");
        assert_eq!(parsed["frame_kind"], "page", "{kind}");
    }

    /// **The column's geometry on a drawn mark survives the write.**
    /// This struct is the boundary: a field it does not name is parsed away,
    /// so a page that starts reporting where the column was would reach the
    /// log with nothing - and the black column is exactly what these fields
    /// exist to name. A record that measures nothing writes no key at all.
    #[test]
    fn the_drawn_marks_geometry_survives_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut mark = record("drawn");
        mark.state = Some("conversation".to_owned());
        mark.scroll_top = Some(17_402.5);
        mark.scroll_height = Some(31_204.0);
        mark.client_height = Some(812.0);
        mark.rows = Some(9);
        mark.rows_visible = Some(0);
        mark.pin_refused = Some(true);
        append(dir.path(), &[mark, record("frame")], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let lines: Vec<serde_json::Value> =
            text.lines().map(|line| serde_json::from_str(line).expect("a JSON line")).collect();
        assert_eq!(lines[0]["scroll_top"], 17_402.5, "the scroll's own offset: {text}");
        assert_eq!(lines[0]["scroll_height"], 31_204.0, "and its height: {text}");
        assert_eq!(lines[0]["client_height"], 812.0, "and the room it had: {text}");
        assert_eq!(lines[0]["rows"], 9, "the turns it rendered: {text}");
        assert_eq!(lines[0]["rows_visible"], 0, "and the ones with a box: {text}");
        assert_eq!(lines[0]["pin_refused"], true, "and a pin that refused itself: {text}");
        assert!(lines[1].get("scroll_top").is_none(), "no geometry on a frame: {text}");
        assert!(lines[1].get("rows").is_none(), "and no row count: {text}");
    }

    /// **The page's scroll record crosses the shell whole.** This struct is
    /// the boundary the desktop writes through, and a field it does not name
    /// is parsed away before the write. The lines below are page-shaped, so
    /// both the parse and the write are what the assertions exercise; the
    /// fixture is a hand copy of the page's type, not a link to it.
    #[test]
    fn the_pages_scroll_record_survives_the_write() {
        let line = r#"{"schema":"forge-perf/v1","kind":"scroll","run_id":"r","ts_ms":12,"from":1204.0,"to":1150.0,"height":9000.0,"room":812.0,"shrank":true,"rose":true,"foot":false,"reader":false,"aimed":false,"restore_owed":true,"pin":false,"name":"capture-gave-up","surface":"session","session":"Busytools/forge/orchestrator"}"#;
        let parsed: ClientPerfRecord =
            serde_json::from_str(line).expect("the page's scroll record parses");
        let frame: ClientPerfRecord = serde_json::from_str(
            r#"{"schema":"forge-perf/v1","kind":"frame","run_id":"r","ts_ms":18,"frame":3,"ms":12.5,"surface":"session","session":"Busytools/forge/orchestrator"}"#,
        )
        .expect("the page's frame record parses");

        let dir = tempfile::tempdir().expect("tempdir");
        append(dir.path(), &[parsed, frame], MAX_BYTES).expect("append");
        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let lines: Vec<serde_json::Value> =
            text.lines().map(|line| serde_json::from_str(line).expect("a JSON line")).collect();
        let written = &lines[0];
        assert_eq!(written["from"], 1_204.0, "where the column came from: {text}");
        assert_eq!(written["to"], 1_150.0, "and landed: {text}");
        assert_eq!(written["height"], 9_000.0, "the content it moved against: {text}");
        assert_eq!(written["room"], 812.0, "and the room: {text}");
        assert_eq!(written["shrank"], true, "the content shrank: {text}");
        assert_eq!(written["rose"], true, "the foot came up: {text}");
        assert_eq!(written["foot"], false, "it did not land at the foot: {text}");
        assert_eq!(written["reader"], false, "no hand moved it: {text}");
        assert_eq!(written["aimed"], false, "and none was heading to the foot: {text}");
        assert_eq!(written["restore_owed"], true, "a place was owed: {text}");
        assert_eq!(written["pin"], false, "the pin did not write it: {text}");
        assert_eq!(
            written["name"], "capture-gave-up",
            "a scroll record's own reason reaches the log: {text}"
        );
        // A dropped `skip_serializing_if` on any one field writes nulls on
        // every kind, so each is checked rather than a sample.
        for key in [
            "from",
            "to",
            "height",
            "room",
            "shrank",
            "rose",
            "foot",
            "reader",
            "aimed",
            "restore_owed",
            "pin",
        ] {
            assert!(lines[1].get(key).is_none(), "a frame carries no scroll field ({key}): {text}");
        }
    }

    /// A state the page has not been taught yet is carried rather than
    /// refused: a future fifth state must not cost the whole batch.
    #[test]
    fn an_unknown_state_value_is_carried_rather_than_refused() {
        let line = r#"{"schema":"forge-perf/v1","kind":"drawn","run_id":"r","ts_ms":1,"state":"invented"}"#;
        let parsed: ClientPerfRecord =
            serde_json::from_str(line).expect("an unknown state value is carried");
        assert_eq!(parsed.state.as_deref(), Some("invented"));
    }

    /// **The heartbeat evidence on a slow frame survives the write.** The
    /// worker's beats are the only split between a busy main thread and a
    /// page that stopped being scheduled, so the fields must reach the log
    /// exactly as the page wrote them.
    #[test]
    fn the_heartbeat_evidence_on_a_slow_frame_survives_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut slow = record("frame");
        slow.worker_beats = Some(2);
        slow.worker_max_late_ms = Some(1200.5);
        slow.worker_since_beat_ms = Some(80.0);
        slow.worker_expected_beats = Some(5);
        slow.worker_tick_ms = Some(1_000);
        append(dir.path(), &[slow], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let parsed: serde_json::Value = serde_json::from_str(text.trim()).expect("a JSON line");
        assert_eq!(parsed["worker_beats"], 2, "the beat count survives: {text}");
        assert_eq!(parsed["worker_max_late_ms"], 1200.5, "and the worst lateness: {text}");
        assert_eq!(parsed["worker_since_beat_ms"], 80.0, "and the last arrival: {text}");
        assert_eq!(parsed["worker_expected_beats"], 5, "and the beats the gap was due: {text}");
        assert_eq!(parsed["worker_tick_ms"], 1_000, "and the tick it is read against: {text}");
    }

    /// A heartbeat record saying the worker failed to load survives too, so
    /// a broken asset is visible in the log rather than reading as a quiet
    /// page.
    #[test]
    fn a_heartbeat_record_saying_the_worker_failed_survives_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut failed = record("heartbeat");
        failed.heartbeat = Some(false);
        failed.name = Some("worker_load_failed: SecurityError: blocked".to_owned());
        append(dir.path(), &[failed], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let parsed: serde_json::Value = serde_json::from_str(text.trim()).expect("a JSON line");
        assert_eq!(parsed["heartbeat"], false, "the failure flag survives: {text}");
        assert_eq!(
            parsed["name"], "worker_load_failed: SecurityError: blocked",
            "and the cause it carries: {text}",
        );
    }

    /// The other half: a record with none of the heartbeat fields writes no
    /// key at all, so a frame on a page without a worker cannot read as a
    /// zero-beat one. A dropped `skip_serializing_if` would write nulls.
    #[test]
    fn a_record_without_heartbeat_evidence_writes_no_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        append(dir.path(), &[record("frame")], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let parsed: serde_json::Value = serde_json::from_str(text.trim()).expect("a JSON line");
        for key in [
            "worker_beats",
            "worker_max_late_ms",
            "worker_since_beat_ms",
            "worker_expected_beats",
            "worker_tick_ms",
            "heartbeat",
        ] {
            assert!(parsed.get(key).is_none(), "no {key} on a page without one: {text}");
        }
    }

    /// **A dictate frame's transition survives the desktop write.** The page
    /// writes one per received dictate frame, and this struct is the boundary:
    /// a field it does not name is parsed away before the file, which loses
    /// the very evidence a take whose transcribing row vanished needs.
    #[test]
    fn the_dictate_transitions_survive_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let page = concat!(
            r#"{"schema":"forge-perf/v1","kind":"dictate","run_id":"r","ts_ms":1,"#,
            r#""phase":"transcribing","session":"Busytools/forge/orchestrator","generation":7,"#,
            r#""before":"recording"}"#,
            "\n",
            r#"{"schema":"forge-perf/v1","kind":"frame","run_id":"r","ts_ms":2,"frame":1,"ms":9.5}"#,
        );
        let records: Vec<ClientPerfRecord> = page
            .lines()
            .map(|line| serde_json::from_str(line).expect("the page's line parses"))
            .collect();
        append(dir.path(), &records, MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let lines: Vec<serde_json::Value> =
            text.lines().map(|line| serde_json::from_str(line).expect("a JSON line")).collect();
        assert_eq!(lines[0]["phase"], "transcribing", "the transition survives: {text}");
        assert_eq!(
            lines[0]["session"], "Busytools/forge/orchestrator",
            "and the seat rides the log's own key: {text}"
        );
        assert_eq!(lines[0]["generation"], 7, "and the take's own number: {text}");
        assert_eq!(lines[0]["before"], "recording", "and the phase before it: {text}");
        for key in ["phase", "generation", "before"] {
            assert!(
                lines[1].get(key).is_none(),
                "a frame carries no dictate field ({key}): {text}"
            );
        }
    }

    /// **The chat machinery's lines survive the write.** A trim and a walk's
    /// closing line are what the 2026-12-06 foot storm is read from, and this
    /// struct is the boundary: a field it does not name is parsed away before
    /// the log, which loses the very evidence the trim and the walk exist to
    /// carry. A trim line carries the window's bytes, the rows it dropped and
    /// the cut it took; a walk's closing line carries the turn it walked
    /// toward, the step it reached and why it stopped.
    #[test]
    fn the_chat_machinery_lines_survive_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let page = concat!(
            r#"{"schema":"forge-perf/v1","kind":"chat","run_id":"r","ts_ms":1,"#,
            r#""what":"trim","bytes":8600000,"dropped":4,"page_cut":true,"#,
            r#""session":"Busytools/forge/orchestrator"}"#,
            "\n",
            r#"{"schema":"forge-perf/v1","kind":"chat","run_id":"r","ts_ms":2,"#,
            r#""what":"walk","target":"forge_nudge_12_ab12cd34","step":12,"#,
            r#""stopped":"limit","session":"Busytools/forge/orchestrator"}"#,
            "\n",
            r#"{"schema":"forge-perf/v1","kind":"chat","run_id":"r","ts_ms":3,"#,
            r#""what":"trim","bytes":9000000,"dropped":1,"page_cut":false,"#,
            r#""session":"Busytools/forge/orchestrator"}"#,
        );
        let records: Vec<ClientPerfRecord> = page
            .lines()
            .map(|line| serde_json::from_str(line).expect("the page's line parses"))
            .collect();
        append(dir.path(), &records, MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let lines: Vec<serde_json::Value> =
            text.lines().map(|line| serde_json::from_str(line).expect("a JSON line")).collect();
        assert_eq!(lines[0]["what"], "trim", "the trim's own line survives: {text}");
        assert_eq!(lines[0]["bytes"], 8_600_000_u64, "with the window before the cut: {text}");
        assert_eq!(lines[0]["dropped"], 4, "and the rows it dropped: {text}");
        assert_eq!(lines[0]["page_cut"], true, "and the cut it took: {text}");
        for key in ["target", "step", "stopped"] {
            assert!(lines[0].get(key).is_none(), "a trim carries no walk-only key ({key}): {text}");
        }
        assert_eq!(lines[1]["what"], "walk", "the walk's closing line survives: {text}");
        assert_eq!(
            lines[1]["target"], "forge_nudge_12_ab12cd34",
            "with the turn it walked toward: {text}"
        );
        assert_eq!(lines[1]["step"], 12, "and the step it reached: {text}");
        assert_eq!(lines[1]["stopped"], "limit", "and why it stopped: {text}");
        for key in ["bytes", "dropped", "page_cut"] {
            assert!(lines[1].get(key).is_none(), "a walk carries no trim-only key ({key}): {text}");
        }
        // **A false cut is a fact, not an absent key.** A trim that only
        // dropped older runs writes `page_cut: false` while an earlier trim's
        // cut may still stand; a writer that skipped the false would leave
        // the two cases indistinguishable in the log.
        assert_eq!(lines[2]["what"], "trim", "a run-only trim's line survives: {text}");
        assert_eq!(
            lines[2]["page_cut"], false,
            "and its false cut survives as false, not as an absent key: {text}"
        );
    }

    /// **The switch gap's marks survive the write (#2513).** The click, the
    /// subscribe with its unprompted flag, the snapshot's size and parse, and
    /// the connection window's counters are the evidence this instrument
    /// exists for; a field the shell does not name is parsed away silently.
    #[test]
    fn the_switch_gap_marks_survive_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut click = record("click");
        click.session = Some("forge/orchestrator".to_owned());
        let mut subscribe = record("subscribe");
        subscribe.auto = Some(true);
        subscribe.declare = Some(false);
        subscribe.since_click_ms = Some(1_750.5);
        subscribe.write_waited_ms = Some(12.5);
        let mut snapshot = record("snapshot");
        snapshot.chars = Some(2_200_000);
        snapshot.parse_ms = Some(38.5);
        let mut connection = record("connection");
        connection.subscribes = Some(15);
        connection.snapshot_chars = Some(33_000_000);
        connection.subscribe_rate = Some(1.5);
        connection.snapshot_chars_per_s = Some(3_300_000.0);
        append(dir.path(), &[click, subscribe, snapshot, connection], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let lines: Vec<serde_json::Value> =
            text.lines().map(|line| serde_json::from_str(line).expect("a JSON line")).collect();
        assert_eq!(lines[1]["auto"], true, "the unprompted flag survives: {text}");
        assert_eq!(lines[1]["declare"], false, "and the declare flag: {text}");
        assert_eq!(lines[1]["since_click_ms"], 1_750.5, "and the click gap: {text}");
        assert_eq!(lines[1]["write_waited_ms"], 12.5, "and the shell's write wait: {text}");
        assert_eq!(lines[2]["chars"], 2_200_000, "the snapshot's length: {text}");
        assert_eq!(lines[2]["parse_ms"], 38.5, "and its parse time: {text}");
        assert_eq!(lines[3]["subscribes"], 15, "the window's subscribe count: {text}");
        assert_eq!(lines[3]["snapshot_chars"], 33_000_000, "and its snapshot chars: {text}");
        assert_eq!(lines[3]["subscribe_rate"], 1.5, "and the rate: {text}");
        assert_eq!(lines[3]["snapshot_chars_per_s"], 3_300_000.0, "and the char rate: {text}");
    }

    /// **The page's own JSON is the boundary (#2513).** A field the struct
    /// does not name is parsed away before the write, so this pins the page's
    /// shapes rather than a hand-built struct: a `subscribe` with its flags
    /// and click gap, and a `snapshot` with its size and parse time.
    #[test]
    fn a_page_record_with_the_switch_gap_marks_reaches_the_log() {
        let dir = tempfile::tempdir().expect("tempdir");
        let page = concat!(
            r#"{"schema":"forge-perf/v1","kind":"subscribe","run_id":"r","ts_ms":1,"#,
            r#""session":"forge/orchestrator","declare":false,"auto":true,"since_click_ms":1750.5,"#,
            r#""write_waited_ms":12.5}"#,
            "\n",
            r#"{"schema":"forge-perf/v1","kind":"snapshot","run_id":"r","ts_ms":2,"#,
            r#""chars":2200000,"parse_ms":38.5,"surface":"home"}"#,
        );
        let records: Vec<ClientPerfRecord> = page
            .lines()
            .map(|line| serde_json::from_str(line).expect("the page's line parses"))
            .collect();
        append(dir.path(), &records, MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        assert!(text.contains("\"auto\":true"), "the flag reaches the log: {text}");
        assert!(text.contains("\"since_click_ms\":1750.5"), "and the click gap: {text}");
        assert!(text.contains("\"chars\":2200000"), "the snapshot's size reaches it: {text}");
        assert!(text.contains("\"parse_ms\":38.5"), "and its parse time: {text}");
    }

    /// The other half: a record with no state writes no key at all, so a
    /// frame cannot read as a drawn mark.
    #[test]
    fn a_record_without_a_state_writes_no_state_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        append(dir.path(), &[record("frame")], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        let parsed: serde_json::Value = serde_json::from_str(text.trim()).expect("a JSON line");
        assert!(parsed.get("state").is_none(), "no state on a frame: {text}");
    }

    /// **A browser mark names its surface and the page it happened on**
    /// (#2645): the profile and tab are what a gesture and the frame that
    /// answers it are paired by, and the run is what groups them with the
    /// page's own records.
    #[test]
    fn a_browser_mark_names_its_surface_and_page() {
        let input =
            browser_input_record("mouse:press", Some("Busytools/default"), 2, "run-7", 1_700_000);
        assert_eq!(input.schema, "forge-perf/v1");
        assert_eq!(input.kind, "input");
        assert_eq!(input.run_id, "run-7");
        assert_eq!(input.ts_ms, 1_700_000);
        assert_eq!(input.surface.as_deref(), Some("browser"));
        assert_eq!(input.tab, Some(2));
        assert_eq!(input.profile.as_deref(), Some("Busytools/default"));
        assert_eq!(input.name.as_deref(), Some("mouse:press"));
        assert!(input.seq.is_none(), "an input carries no frame sequence");

        let paint = browser_paint_record(None, 2, 41, "run-7", 1_700_040);
        assert_eq!(paint.kind, "paint");
        assert_eq!(paint.seq, Some(41));
        assert_eq!(paint.tab, Some(2));
        assert_eq!(paint.surface.as_deref(), Some("browser"));
        assert!(paint.profile.is_none(), "a page with no name still marks");
        assert!(paint.name.is_none(), "a paint carries no gesture name");
    }

    /// **Only the first frame after a gesture is the round trip**, and only
    /// the gesture's own tab's: another tab's frame answers nothing, and a
    /// second one is the picture moving on rather than the answer.
    #[test]
    fn a_paint_is_owed_once_to_the_gestures_tab() {
        let mut awaiting: Option<u16> = None;
        assert!(!paint_owed(&mut awaiting, 2), "no gesture, no round trip");
        awaiting = Some(2);
        assert!(!paint_owed(&mut awaiting, 3), "another tab's frame answers nothing");
        assert_eq!(awaiting, Some(2), "and the gesture is still waiting");
        assert!(paint_owed(&mut awaiting, 2), "its own tab's frame is the answer");
        assert!(!paint_owed(&mut awaiting, 2), "and only the first one");
    }

    /// **The browser's fields are named here or lost**: this struct is the
    /// boundary the page's records and the shell's own pass through, and a
    /// field it does not know is parsed away before the write.
    #[test]
    fn the_browser_marks_carry_their_page_into_the_log() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input =
            browser_input_record("mouse:press", Some("Busytools/default"), 2, "run-7", 1_700_000);
        let paint = browser_paint_record(Some("Busytools/default"), 2, 41, "run-7", 1_700_040);
        append(dir.path(), &[input, paint], MAX_BYTES).expect("append");

        let text = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        assert!(text.contains("\"surface\":\"browser\""), "the surface reaches the log: {text}");
        assert!(text.contains("\"tab\":2"), "and the page's tab: {text}");
        assert!(text.contains("\"seq\":41"), "and the frame's sequence: {text}");
        assert!(text.contains("\"name\":\"mouse:press\""), "and the gesture: {text}");
        assert!(
            text.contains("\"profile\":\"Busytools/default\""),
            "and the profile it happened on: {text}",
        );
    }

    /// The cap is armed at its own boundary: a file exactly AT the cap
    /// rolls to `.1` and the fresh file holds only what came after.
    #[test]
    fn a_file_at_the_cap_rolls_to_one_before_the_next_batch() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(PERF_LOG_NAME), "x".repeat(50)).expect("seed at the cap");
        append(dir.path(), &[record("summary")], 50).expect("append");

        assert!(rolled_path(dir.path()).exists(), "a file exactly at the cap rolls to .1");
        let fresh = std::fs::read_to_string(dir.path().join(PERF_LOG_NAME)).expect("read back");
        assert_eq!(fresh.lines().count(), 1, "only the new batch is in the fresh file: {fresh}");
    }
}
