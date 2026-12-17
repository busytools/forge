//! The seat records, as the catch-up a returning page is handed.
//!
//! **Rust keeps a copy of what the page folds.** The page is still told
//! every frame as it arrives - the bridge forwards the stream, and
//! `client/src/session/apply.ts`'s fold still runs there - so what is HERE
//! is the one thing a parked page cannot rebuild for itself: the record as
//! of the moment it looked away, folded the same way the page's own fold
//! would have folded it. A heartbeat that finds the page was away hands it
//! back (see `bridge.rs`'s reconcile).
//!
//! **The record's shape is the server's own snapshot** (`transport/wire.rs`'
//! `SessionWire`), held as JSON. Two consequences keep this port small and
//! faithful at once:
//!
//! - Where the TS handler merely REPLACES a field with the payload's value
//!   (work, git, monitors, tasks, the catalogues), this stores the value
//!   verbatim - the page's own read (`session/wire.ts`'s `sessionFrom`)
//!   narrows it the same way it narrows a snapshot, so there is one narrowing
//!   in the system, on the read.
//! - Where the TS handler FOLDS - the asks queue, the prompt pile, the turn
//!   append, the in-flight header - this folds too, because those are state
//!   rather than a view's shape. One clause cannot be exact: the turn append
//!   asks the chat fold whether a frame draws, and the fold stays TS by
//!   decision, so `opens_a_turn` tests the cases the fold's own comments
//!   name and says so.
//!
//! **A take is not here, deliberately**: it belongs to the connection that
//! started it (the wire's own composer says "no take and no notice"), so the
//! page's own fold is the only place one lives and the `dictate_*` frames
//! touch no record.
//!
//! Every field name below was taken off `apply.ts` (which itself took them
//! off the Rust side).

use std::collections::HashMap;

use forge_primitives::SessionSlot;
use serde_json::{Map, Value, json};

use crate::socket::{AskOrigin, Socket};

/// Whether one lifecycle state settles a queued-prompt row.
///
/// The vocabulary is `queued`, `sent` and `not_sent`: the last two settle the
/// row, and `not_sent` crosses as `{"not_sent": {"reason": ...}}` because its
/// words ride on it. `queued` leaves the row waiting, and so does anything
/// this build does not name.
fn settles(state: &Value) -> bool {
    state.as_str() == Some("sent") || state.get("not_sent").is_some()
}

/// `PermissionMode`, as its own serde writes it: camelCase, not snake.
const MODES: [&str; 6] = ["default", "acceptEdits", "plan", "dontAsk", "auto", "bypassPermissions"];

/// `EffortLevel`, as the core's own enum serialises.
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The updates that replace the seat's whole record rather than patching it:
/// a new occupant under the slot, or the first connect. Answering them is a
/// fresh read, which the app half performs (a subscribe's own snapshot).
const REPLACES: [&str; 3] = ["spawning", "connected", "session_replaced"];

/// The REPLACES variants that reset the seat's stream run: a `connected` or
/// `session_replaced` seal names a new occupant under the slot and restarts
/// the server's counter at one. `spawning` names no occupant and resets
/// nothing.
const SEALS: [&str; 2] = ["connected", "session_replaced"];

/// The fields a stale same-epoch answer still carries current values for:
/// the read-only slices that move without seat frames. The composer is left
/// out - it is the record's own, not a read-only view - and every other
/// field is rebuilt by the folded frames the record already holds.
const READ_ONLY_SLICES: [&str; 4] = ["diff", "reviews", "tree_reviews", "resume_sessions"];

/// One subject's held state.
pub enum Held {
    /// The record, as the server's snapshot shape carries it.
    Ready(Value),
    /// A subscribe the core refused, with its words.
    Refused(String),
}

/// Every subject the shell READS: a seat's record, and the home roster the
/// ask rule folds. Nothing else is copied here.
///
/// **The fold runs on every frame; the readers are the catch-up and the ask
/// rule.** The page is told about every frame as it arrives (the bridge
/// forwards the stream), so a record here is not a notice. A seat's copy is
/// read by `catch_up` when a parked page comes back. The home's copy is read
/// by the ask and wait rules in the shell's own half, on every read of the
/// roster and on every patch that moves it. The fold re-reads nothing and
/// replays no pile: the page's stores and folds do that off the frames, and
/// the roster moves arrive as the home's own patches, which `patch` folds
/// like any other subject's.
///
/// **Every other subject is left out.** A reconcile asks the server for
/// nothing (rule 32), so a copy of the board or a catalogue would be one
/// nothing ever read: the page's own stores fold those subjects off the
/// frames, and holding a second copy here was surplus.
pub struct Records {
    subjects: HashMap<String, Held>,
    /// How many frames have really moved each subject's record since this
    /// process held it - the changes a whole re-read would find, not the
    /// frames the fold ignored.
    ///
    /// **What says a whole re-read would find something new.** A returning
    /// page's over-bound seat is read rather than handed over, and the read
    /// is worth its encode only when the record moved since the last one: a
    /// snapshot - a whole read's own answer - is not news, so only the
    /// frames folded by `apply` count here (see `Bridge::catch_up`).
    moved: HashMap<String, u64>,
}

impl Default for Records {
    fn default() -> Self {
        Self::new()
    }
}

impl Records {
    pub fn new() -> Self {
        Self { subjects: HashMap::new(), moved: HashMap::new() }
    }

    /// How many `update` frames `apply` has really folded into this subject's
    /// record, which `Bridge::catch_up` weighs a whole re-read against.
    ///
    /// A `patch` frame is not counted: it updates the record it names when it
    /// arrives, and the fields it carries never include the conversation the
    /// re-read is about.
    pub fn moved(&self, key: &str) -> u64 {
        self.moved.get(key).copied().unwrap_or(0)
    }

    /// A snapshot for a subject this side reads: a seat's record, or the home
    /// roster the ask rule folds. Any other subject is dropped - the page's
    /// own store holds it, and this half never reads it back out.
    ///
    /// Answers `true` when a seat's record was written: a whole read's own
    /// answer, which the shell's catch-up beat counts as that seat's read
    /// (see `Bridge`'s snapshot arm).
    pub fn snapshot(&mut self, subject: &Value, data: Value) -> bool {
        self.adopt_snapshot(subject, data, true).0
    }

    /// Take one snapshot answer for a subject this side reads, answering
    /// `(written, run_changed)`.
    ///
    /// **A fresh answer replaces the record**; a stale one keeps the folded
    /// record, because frames the shell folded after the answer was encoded
    /// are not in it, and taking the four read-only slices (`diff`,
    /// `reviews`, `tree_reviews`, `resume_sessions`) when the answer names
    /// the same occupant. The first bool is true only when a seat's record
    /// was written; a non-seat subject (the home roster) is always written
    /// and never counts as a seat write.
    ///
    /// **`run_changed` is the seat's run verdict on a fresh answer**: the
    /// header's occupant differs from the held record's (`header.session_id`,
    /// missing and null both read as none), or the same occupant's count
    /// lowered (`header.seq` strictly below the held record's), which with
    /// no folds since the ask is a server restart. A record this side does
    /// not hold yet, a normal advance and a non-seat subject never change
    /// the run.
    pub fn adopt_snapshot(
        &mut self,
        subject: &Value,
        mut data: Value,
        fresh: bool,
    ) -> (bool, bool) {
        let key = subject_key(subject);
        if key.is_empty() || (subject.get("session").is_none() && key != "home") {
            return (false, false);
        }
        if subject.get("session").is_none() {
            self.subjects.insert(key, Held::Ready(data));
            return (false, false);
        }
        if !fresh {
            let same_epoch = matches!(
                self.subjects.get(&key),
                Some(Held::Ready(previous)) if epoch_of(previous) == epoch_of(&data)
            );
            if same_epoch
                && let Some(Held::Ready(record)) = self.subjects.get_mut(&key)
                && let (Some(record), Some(answer)) = (record.as_object_mut(), data.as_object_mut())
            {
                for field in READ_ONLY_SLICES {
                    if let Some(value) = answer.remove(field) {
                        record.insert(field.to_owned(), value);
                    }
                }
            }
            return (false, false);
        }
        let run_changed = match self.subjects.get(&key) {
            Some(Held::Ready(previous)) => {
                let epoch_changed = epoch_of(previous) != epoch_of(&data);
                let lowered = matches!(
                    (
                        previous.pointer("/header/seq").and_then(Value::as_u64),
                        data.pointer("/header/seq").and_then(Value::as_u64),
                    ),
                    (Some(held), Some(next)) if next < held
                );
                epoch_changed || lowered
            }
            _ => false,
        };
        self.subjects.insert(key, Held::Ready(data));
        (true, run_changed)
    }

    /// A subscribe the core refused: the seat answers "refused" so a page
    /// draws the reason rather than an empty seat. A non-seat refusal has no
    /// record to answer here - the page that asked draws its own.
    pub fn refuse(&mut self, key: &str, why: &str) {
        if !key.starts_with("session:") {
            return;
        }
        self.subjects.insert(key.to_owned(), Held::Refused(why.to_owned()));
    }

    /// Fold one `patch` frame into its subject's record.
    ///
    /// **A patch carries the fields that moved and nothing else** (an absent
    /// field means unchanged), so it merges at the record's top level - the
    /// same rule the page applies to the same frames, except for the home's
    /// three lists, which cross as id-addressed entries and are folded by
    /// [`home_patch`]. The fold exists because the record this side hands a
    /// parked page is the copy it folded: an unfolded patch would be reverted
    /// by the catch-up snapshot built before it, and no later patch re-sends
    /// those fields.
    ///
    /// Answers whether a record this side holds took it. **A home patch this
    /// build cannot place answers false**, and the caller asks for one whole
    /// read rather than keeping a roster it could not fold.
    pub fn patch(&mut self, subject: &Value, data: &Value) -> bool {
        let key = subject_key(subject);
        let Some(Held::Ready(record)) = self.subjects.get_mut(&key) else {
            return false;
        };
        if key == "home" {
            return home_patch(record, data);
        }
        let (Some(record), Some(patch)) = (record.as_object_mut(), data.as_object()) else {
            return false;
        };
        for (field, value) in patch {
            record.insert(field.clone(), value.clone());
        }
        true
    }

    /// The record a reader wants, or the refusal's words, or None for a
    /// subject this client does not hold. `None` is a state too - a page
    /// draws "not read yet" rather than an empty seat.
    pub fn read(&self, key: &str) -> Option<Result<&Value, &str>> {
        self.subjects.get(key).map(|held| match held {
            Held::Ready(value) => Ok(value),
            Held::Refused(why) => Err(why.as_str()),
        })
    }

    /// Let a subject go: the last page reader has left, and nothing here is
    /// left to answer. The wire subscription is the caller's own to give
    /// back, and a later subscribe reads afresh.
    pub fn release(&mut self, key: &str) {
        self.subjects.remove(key);
        self.moved.remove(key);
    }

    /// Fold one `update` frame's variant into its seat's record. Answers the
    /// seats a REPLACES frame took a new occupant for: those are asked for
    /// again, because what such a frame carries is not a record.
    pub fn apply(&mut self, update: &Value) -> Vec<String> {
        let Some((name, payload)) = variant_of(update) else {
            return Vec::new();
        };
        // A seat is addressed by its slot; a keyless update belongs to no
        // record this fold keeps (the home moves by its own patches, and the
        // page's fold reads the frames directly), and a seat this client
        // never subscribed to is not this client's to keep.
        let Some(key) = seat_key_of(update) else {
            return Vec::new();
        };
        let Some(Held::Ready(record)) = self.subjects.get_mut(&key) else {
            return Vec::new();
        };
        if REPLACES.contains(&name) {
            // **A new occupant under the slot, or the first connect.** What
            // the frame carries is not a record - the seat's own session facts
            // and the folded transcript - so only a fresh read answers it. The
            // record held now stays readable until that read lands, which is
            // the TS store's `replaceWanted` - and its frames-counter guard
            // against a stale answer has no work here: a read and the frames
            // share this connection's own order, so the answer can never be
            // older than what is already held.
            return vec![key];
        }
        // **A frame the fold ignored is not news.** `seat_update` answers
        // whether the record really moved; what it ignores - a re-delivered
        // frame, an unknown variant, one restating what is already held -
        // must not make a whole re-read look worth its encode.
        if seat_update(record, name, payload) {
            *self.moved.entry(key).or_insert(0) += 1;
        }
        Vec::new()
    }

    /// Whether the copy already covers the number a repair frame carries.
    ///
    /// **A repair is the page's own gap being filled, and the shell folds the
    /// same stream**, so a frame numbered at or below the fold's high-water
    /// mark is already in the copy: folding it again would undo what later
    /// frames settled - a second `connection_failed` clears the queue again,
    /// a doubled chat frame draws twice. This is the shell's half of the
    /// page's #2564 rule. A record this side does not hold, or one with no
    /// number yet, covers nothing.
    pub fn covers(&self, update: &Value, seq: u64) -> bool {
        let Some(key) = seat_key_of(update) else { return false };
        let Some(Held::Ready(record)) = self.subjects.get(&key) else { return false };
        let next = record
            .get("header")
            .and_then(|header| header.get("seq"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        // `header.seq` is the number the copy's next frame will bear, so the
        // copy covers everything below it.
        next > seq
    }

    /// Record the number a seat's frame carried, so the copy this side hands
    /// a returning page says how far its fold has reached.
    ///
    /// **The catch-up record is only taken by a page if its `header.seq`
    /// agrees with the stream** (`client/src/session/live.ts` drops an answer
    /// the frames have outrun). This half folds every frame a seat streams,
    /// ring or no ring, so its count is the authority for what the record
    /// covers - without it the copy stays at the number of the last whole
    /// read and a page that has since drawn frames discards it.
    ///
    /// **A REPLACES frame records nothing.** It is numbered on the run it
    /// ends, and the read that answers it restarts the count; the record it
    /// leaves is the previous occupant's until that answer lands.
    pub fn reached(&mut self, update: &Value, seq: u64, span: u64) {
        if variant_of(update).is_some_and(|(name, _)| REPLACES.contains(&name)) {
            return;
        }
        let Some(key) = seat_key_of(update) else { return };
        let Some(Held::Ready(record)) = self.subjects.get_mut(&key) else { return };
        let next = seq.saturating_add(span.max(1));
        if let Some(header) = record.get_mut("header").and_then(Value::as_object_mut) {
            // **Monotone.** A frame numbered inside a stretch the record has
            // already covered - a replay, a repair, a re-delivery after a
            // rewind - must not walk the count back: the next catch-up would
            // then read as stale to a page that has drawn further.
            let held = header.get("seq").and_then(Value::as_u64).unwrap_or(0);
            header.insert("seq".to_owned(), Value::from(next.max(held)));
        }
    }
}

/// The variant's own name, for a caller that routes on it.
pub(crate) fn variant_name(update: &Value) -> Option<&str> {
    variant_of(update).map(|(name, _)| name)
}

/// Whether `seat_update` folds this update's variant into its seat record.
///
/// **A hand-kept list, kept in lockstep with `seat_update`'s match arms**
/// except the page-only moment named below. A parked `seat_frames` answer
/// withholds exactly these frames; any other variant still reaches the page
/// through the parked ring, so a page-level event is never lost (rule 25).
///
/// **One folded arm is deliberately excluded.** `mcp_operation_error` is a
/// moment the page folds from the frame itself, and a snapshot resets it to
/// null; it parks unnumbered and reaches the page. `connection_failed` is
/// rebuilt here (the record clears the queue and writes the `queue_ended`
/// ending line), so it is withheld like the rest. The separate
/// `bridge::rebuilt_by_records` names only the park's chat case, not this
/// set.
pub(crate) fn rebuilt_by_record(update: &Value) -> bool {
    matches!(
        variant_name(update),
        Some(
            "connection_failed"
                | "machine_turn"
                | "chat_appended"
                | "hook_observation"
                | "context_usage_snapshot"
                | "mcp_snapshot"
                | "work_changed"
                | "monitors_changed"
                | "background_tasks_changed"
                | "processes_changed"
                | "slash_commands_changed"
                | "subagents_changed"
                | "subagent_cards_changed"
                | "file_index_changed"
                | "permission_request"
                | "question_request"
                | "slack_post_pending"
                | "browser_hand_off_pending"
                | "terminal_hand_off_pending"
                | "document_hand_off_pending"
                | "terminal_changed"
                | "settings_write_pending"
                | "vault_ask_pending"
                | "prompt_queued"
                | "prompt_lifecycle"
                | "prompt_cancel_resolved"
                | "pending_interaction_resolved"
                | "slack_draft_resolved"
                | "browser_hand_off_resolved"
                | "terminal_hand_off_resolved"
                | "document_hand_off_resolved"
                | "settings_write_resolved"
                | "vault_ask_resolved"
                | "turn_complete"
                | "turn_cancelled"
                | "turn_error"
        )
    )
}

/// A unit variant's payload, so `variant_of` hands one shape for both.
static NO_PAYLOAD: Value = Value::Null;

/// The variant's name and payload, as the core's externally tagged enums
/// cross (`{"chat_appended": {...}}`, or a bare string for a unit variant).
fn variant_of(update: &Value) -> Option<(&str, &Value)> {
    match update {
        Value::String(name) => Some((name.as_str(), &NO_PAYLOAD)),
        Value::Object(map) => map.iter().next().map(|(name, payload)| (name.as_str(), payload)),
        _ => None,
    }
}

/// The seat an update names, through its payload's own `key` - the one place
/// that reaches into a variant's fields, exactly as `protocol.ts`'s
/// `slotOf` does.
pub(crate) fn seat_key_of(update: &Value) -> Option<String> {
    let (_, payload) = variant_of(update)?;
    let key = payload.get("key")?;
    let (Some(org), Some(project), Some(label)) = (
        key.get("org").and_then(Value::as_str),
        key.get("project").and_then(Value::as_str),
        key.get("label").and_then(Value::as_str),
    ) else {
        return None;
    };
    Some(slot_key(&SessionSlot::new(org, project, label)))
}

/// The occupant a seat record's header names; missing and null both read as
/// none.
fn epoch_of(record: &Value) -> Option<&str> {
    record.pointer("/header/session_id").and_then(Value::as_str)
}

/// Whether a numbered update is a `connected` or `session_replaced` seal,
/// which resets the seat's stream run.
pub(crate) fn is_seal(update: &Value) -> bool {
    variant_of(update).is_some_and(|(name, _)| SEALS.contains(&name))
}

/// A subject as the TS side keys it, mirroring `protocol.ts`'s `subjectKey`.
///
/// **A project's board is an object subject too**, and not a seat: its key
/// carries the org and name the wire sends, so two projects on one connection
/// hold two subscriptions.
pub fn subject_key(subject: &Value) -> String {
    if let Some(s) = subject.as_str() {
        return s.to_owned();
    }
    if let Some(board) = subject.get("board") {
        let (Some(org), Some(name)) =
            (board.get("org").and_then(Value::as_str), board.get("name").and_then(Value::as_str))
        else {
            return String::new();
        };
        return format!("board:{org}\u{0}{name}");
    }
    let Some(session) = subject.get("session") else { return String::new() };
    let (Some(org), Some(project), Some(label)) = (
        session.get("org").and_then(Value::as_str),
        session.get("project").and_then(Value::as_str),
        session.get("label").and_then(Value::as_str),
    ) else {
        return String::new();
    };
    slot_key(&SessionSlot::new(org, project, label))
}

/// A slot as the key this half and the page hold its record under.
pub(crate) fn slot_key(slot: &SessionSlot) -> String {
    format!("session:{}\u{0}{}\u{0}{}", slot.org(), slot.project(), slot.label())
}

/// The home's own patch: its three lists fold by id, every other field is
/// replaced whole. `false` when the patch is not the shape this build folds,
/// and nothing is written in that case.
///
/// **The ids are the ones the records themselves carry** - a project by its
/// org and name, a seat by its slot, a fleet row by its project - exactly as
/// the page's own fold reads them (`client/src/wire/patch.ts`). The roster
/// here is the copy the ask and wait rules read, so it must fold the same
/// frames the page folds and not a field behind.
fn home_patch(record: &mut Value, patch: &Value) -> bool {
    let (Some(record), Some(patch)) = (record.as_object_mut(), patch.as_object()) else {
        return false;
    };
    let mut staged: Vec<(String, Value)> = Vec::with_capacity(patch.len());
    for (field, value) in patch {
        let folded = match field.as_str() {
            "projects" => fold_entries(record.get("projects"), value, |row| {
                // **The identity is org and name**, the pair the server keys
                // a project entry by: the view also carries sessions and
                // paths, and any of those moving must not read as a
                // different project.
                let project = row.get("project")?;
                Some(json!({ "org": project.get("org")?, "name": project.get("name")? }))
            }),
            "agents" => fold_entries(record.get("agents"), value, |row| row.get("slot").cloned()),
            "fleet" => fold_entries(record.get("fleet"), value, |row| row.get("project").cloned()),
            _ => Some(value.clone()),
        };
        let Some(folded) = folded else { return false };
        staged.push((field.clone(), folded));
    }
    for (field, value) in staged {
        record.insert(field, value);
    }
    true
}

/// One list field's delta: a `set` replaces the entry holding that id where
/// it stands (or appends one the list does not hold), a `removed` takes its
/// entry out. `None` when either side is not the shape the server writes.
fn fold_entries(
    list: Option<&Value>,
    entries: &Value,
    id_of: impl Fn(&Value) -> Option<Value>,
) -> Option<Value> {
    let mut next = list?.as_array()?.clone();
    for entry in entries.as_array()? {
        let op = entry.get("op").and_then(Value::as_str)?;
        let id = entry.get("id")?;
        let at = next.iter().position(|held| id_of(held).as_ref() == Some(id));
        match op {
            "set" => {
                let fresh = entry.get("record")?;
                if !fresh.is_object() {
                    return None;
                }
                match at {
                    Some(at) => next[at] = fresh.clone(),
                    None => next.push(fresh.clone()),
                }
            }
            "removed" => {
                if let Some(at) = at {
                    next.remove(at);
                }
            }
            _ => return None,
        }
    }
    Some(Value::Array(next))
}

/// Fold one seat update into the record. `true` when the record really moved -
/// a re-delivered frame must not read as news.
///
/// The arms: a frame the record has nothing to do with leaves it alone
/// (the ignored list and every unknown variant), and a frame that folds
/// state folds it here exactly as `apply.ts` folds it there.
fn seat_update(record: &mut Value, name: &str, payload: &Value) -> bool {
    let Some(record) = record.as_object_mut() else { return false };
    match name {
        "connection_failed" => {
            // The CLI the rows were written to is gone, so the pile goes and
            // the last row leaves the ending line the page draws, exactly as
            // `apply.ts` folds it: the snapshot a returning page reads has no
            // frame left to carry the line.
            let queue = queue_of(record);
            if queue.is_empty() {
                return false;
            }
            set_queue(record, Vec::new());
            if let Some(last) = queue.last() {
                let state = record.entry("state".to_owned()).or_insert_with(|| json!({}));
                if let Some(state) = state.as_object_mut() {
                    state.insert(
                        "queue_ended".to_owned(),
                        json!({
                            "text": last.get("text").cloned().unwrap_or(Value::Null),
                            "state": "not_sent",
                            "reason": "the session ended before this prompt ran",
                            "source": last.get("source").cloned().unwrap_or(Value::Null),
                        }),
                    );
                }
            }
            true
        }
        // **The machine turn, as the core announces it.** A handoff displaces
        // a compaction, exactly as `apply.ts` folds it; its end leaves none -
        // and the page's own read, not this mirror, asks the record again for a
        // compaction still running under it.
        "machine_turn" => {
            let Some(composer) = record.get_mut("composer").and_then(Value::as_object_mut) else {
                return false;
            };
            let next = match payload.get("machine").and_then(Value::as_str) {
                Some(turn @ ("handoff" | "compacting")) => Value::String(turn.to_owned()),
                _ => Value::Null,
            };
            if composer.get("machine") == Some(&next) {
                return false;
            }
            composer.insert("machine".to_owned(), next);
            true
        }
        "chat_appended" => {
            let Some(msg) = payload.get("msg") else { return false };
            let mut moved = false;
            if let Some(conversation) = record.get_mut("conversation")
                && let Some(turns) = conversation.get_mut("turns")
            {
                moved |= append_frame(turns, msg);
            }
            if let Some(composer) = record.get_mut("composer") {
                moved |= machine_of(composer, msg);
            }
            if let Some(header) = record.get_mut("header") {
                moved |= header_from(header, msg);
            }
            moved
        }
        "hook_observation" => {
            let Some(header) = record.get_mut("header").and_then(Value::as_object_mut) else {
                return false;
            };
            let mut moved = false;
            if let Some(mode) = known(payload.get("permission_mode"), &MODES)
                && header.get("permission_mode") != Some(&Value::String(mode.clone()))
            {
                header.insert("permission_mode".to_owned(), Value::String(mode));
                moved = true;
            }
            if let Some(effort) = known(payload.get("effort"), &EFFORTS)
                && header.get("effort") != Some(&Value::String(effort.clone()))
            {
                header.insert("effort".to_owned(), Value::String(effort));
                moved = true;
            }
            moved
        }
        "context_usage_snapshot" => {
            // Both halves are `Option` on the update, so an absent key is a
            // fact about the session rather than a field to keep the old
            // value for; a payload carrying neither is the other case and
            // leaves the record as it was. The record's `percent` against the
            // update's `percentage`.
            if payload.get("percentage").is_none() && payload.get("max_tokens").is_none() {
                return false;
            }
            let Some(context) = record
                .get_mut("header")
                .and_then(Value::as_object_mut)
                .and_then(|header| header.get_mut("context"))
                .and_then(Value::as_object_mut)
            else {
                return false;
            };
            let mut moved = false;
            if let Some(percentage) = payload.get("percentage") {
                moved |= set(context, "percent", number_or_null(percentage));
            }
            if let Some(max) = payload.get("max_tokens") {
                moved |= set(context, "max_tokens", number_or_null(max));
            }
            moved
        }
        "mcp_snapshot" => {
            // The payload is the snapshot's own `mcp` shape, held verbatim
            // for the page's read to narrow; a frame naming no snapshot
            // leaves the record as it was.
            if payload.is_null() {
                return false;
            }
            // **A read landing ends the failure the section was drawing**,
            // as the page's own fold says: the stale failure must not
            // outlive the read that superseded it.
            let mut moved = set(record, "mcp", payload.clone());
            moved |= set(record, "mcp_operation_error", Value::Null);
            moved
        }
        // **A refresh that failed is drawn beside the servers the last good
        // read gave**, so the section never goes on as if nothing failed.
        // The payload is `{error: {server_name, operation, message}}`, and a
        // frame with no message is no failure at all.
        "mcp_operation_error" => {
            let Some(error) = payload.get("error") else { return false };
            let Some(message) = error.get("message").and_then(Value::as_str) else { return false };
            if message.is_empty() {
                return false;
            }
            let text = |field: &str| match error.get(field).and_then(Value::as_str) {
                Some(value) => Value::String(value.to_owned()),
                None => Value::Null,
            };
            let block = json!({
                "server_name": text("server_name"),
                "operation": error
                    .get("operation")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                "message": message,
            });
            set(record, "mcp_operation_error", block)
        }
        "work_changed" => {
            let mut moved = false;
            for field in ["work", "git", "pr", "closes"] {
                moved |= set(record, field, payload.get(field).cloned().unwrap_or(Value::Null));
            }
            moved
        }
        "monitors_changed" => set(record, "monitors", array(payload.get("monitors"))),
        "background_tasks_changed" => set(record, "background_tasks", array(payload.get("tasks"))),
        "processes_changed" => {
            if !payload.get("snapshot").is_some_and(Value::is_array) {
                return false;
            }
            record.insert("processes".to_owned(), payload["snapshot"].clone());
            true
        }
        "slash_commands_changed" => set(record, "slash_commands", array(payload.get("commands"))),
        "subagents_changed" => set(record, "subagents", array(payload.get("subagents"))),
        "subagent_cards_changed" => set(record, "subagent_instances", array(payload.get("cards"))),
        "file_index_changed" => match payload.get("index") {
            Some(index) => set(record, "file_index", index.clone()),
            None => false,
        },
        "permission_request" => parked(record, "permission", payload.get("request")),
        "question_request" => parked(record, "question", payload.get("request")),
        "slack_post_pending" => parked(record, "slack_draft", payload.get("draft")),
        "browser_hand_off_pending" => parked(record, "browser_hand_off", payload.get("handoff")),
        "terminal_hand_off_pending" => parked(record, "terminal_hand_off", payload.get("handoff")),
        // **A document hand-off's draft is the whole payload**, as the page's
        // fold has it; every other hand-off names its draft under `handoff`.
        "document_hand_off_pending" => parked(record, "document_hand_off", Some(payload)),
        // The seat's terminal opened, changed or closed: the record's own
        // field is what the strip and the surface's bar read.
        "terminal_changed" => {
            set(record, "terminal", payload.get("terminal").cloned().unwrap_or(Value::Null))
        }
        "settings_write_pending" => parked(record, "settings_write", payload.get("ask")),
        "vault_ask_pending" => parked(record, "vault", payload.get("draft")),
        "vault_batch_ask_pending" => parked(record, "vault_batch", payload.get("draft")),
        "prompt_queued" => {
            let (Some(uuid), Some(words)) = (
                payload.get("uuid").and_then(Value::as_str),
                payload.get("text").and_then(Value::as_str),
            ) else {
                return false;
            };
            let mut queue = queue_of(record);
            if queue.iter().any(|row| row.get("uuid").and_then(Value::as_str) == Some(uuid)) {
                return false;
            }
            queue.push(json!({
                "uuid": uuid,
                "source": payload.get("source").and_then(Value::as_str).unwrap_or("forge"),
                "text": words,
            }));
            set_queue(record, queue);
            // A new row is the next thing to look at, so the last ending goes
            // with it rather than standing beside a queue that has moved on.
            let state = record.entry("state".to_owned()).or_insert_with(|| json!({}));
            if let Some(state) = state.as_object_mut() {
                state.insert("queue_ended".to_owned(), Value::Null);
            }
            true
        }
        "prompt_lifecycle" => {
            let (Some(uuid), Some(state)) =
                (payload.get("uuid").and_then(Value::as_str), payload.get("state"))
            else {
                return false;
            };
            // Only a state this build names settles a row: a shape it does
            // not know leaves it standing, because dropping on a parse miss
            // is the one failure a reader cannot see.
            if !settles(state) {
                return false;
            }
            let queue = queue_of(record);
            let Some(leaving) =
                queue.iter().find(|row| row.get("uuid").and_then(Value::as_str) == Some(uuid))
            else {
                return false;
            };
            // **A refusal leaves the words and its reason where the card was.**
            // The page draws this line itself while it is attached, and the
            // record is what a page catching up reads, so the same shape
            // crosses both ways.
            let ending = state.get("not_sent").map(|refusal| {
                json!({
                    "text": leaving.get("text").cloned().unwrap_or(Value::Null),
                    "state": "not_sent",
                    "reason": refusal.get("reason").cloned().unwrap_or(Value::Null),
                    "source": leaving.get("source").cloned().unwrap_or(Value::Null),
                })
            });
            let remaining: Vec<Value> = queue
                .into_iter()
                .filter(|row| row.get("uuid").and_then(Value::as_str) != Some(uuid))
                .collect();
            set_queue(record, remaining);
            if let Some(ending) = ending {
                let state = record.entry("state".to_owned()).or_insert_with(|| json!({}));
                if let Some(state) = state.as_object_mut() {
                    state.insert("queue_ended".to_owned(), ending);
                }
            }
            true
        }
        "prompt_cancel_resolved" => {
            let Some(uuid) = payload.get("uuid").and_then(Value::as_str) else { return false };
            if payload.get("cancelled") != Some(&Value::Bool(true)) {
                return false;
            }
            let queue = queue_of(record);
            let Some(leaving) =
                queue.iter().find(|row| row.get("uuid").and_then(Value::as_str) == Some(uuid))
            else {
                return false;
            };
            let remaining: Vec<Value> = queue
                .iter()
                .filter(|row| row.get("uuid").and_then(Value::as_str) != Some(uuid))
                .cloned()
                .collect();
            set_queue(record, remaining);
            // The confirmed cancel leaves the ending itself, the same shape
            // the page folds: the lifecycle's `not_sent` may arrive after the
            // row is gone and no longer knows the words.
            let state = record.entry("state".to_owned()).or_insert_with(|| json!({}));
            if let Some(state) = state.as_object_mut() {
                state.insert(
                    "queue_ended".to_owned(),
                    json!({
                        "text": leaving.get("text").cloned().unwrap_or(Value::Null),
                        "state": "not_sent",
                        "reason": "the CLI cancelled it before it ran",
                        "source": leaving.get("source").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
            true
        }
        "pending_interaction_resolved" => {
            let Some(tool_id) = payload.get("tool_id").and_then(Value::as_str) else {
                return false;
            };
            // **The round as well as the call.** A batch reuses one tool id
            // and advances the question index, and the next round's request
            // can land before this round's resolution - clearing on the id
            // alone dropped the ask that had just parked, so every round after
            // the first lost its opening question (the maintainer's live find; #1717). A
            // frame naming no round is an older core, and the id is all it can
            // mean there; a permission's frames never name one.
            let index = payload.get("question_index").and_then(Value::as_u64);
            let asks = array(record.get("pending_asks"));
            let remaining: Vec<Value> = asks
                .iter()
                .filter(|ask| {
                    if ask_tool_id(ask).as_deref() != Some(tool_id) {
                        return true;
                    }
                    match (index, ask_index(ask)) {
                        (Some(wanted), Some(parked)) => wanted != parked,
                        _ => false,
                    }
                })
                .cloned()
                .collect();
            if remaining.len() == asks.len() {
                return false;
            }
            record.insert("pending_asks".to_owned(), Value::Array(remaining));
            true
        }
        "slack_draft_resolved" => clear_ask(record, payload.get("id"), "slack"),
        "browser_hand_off_resolved" => clear_ask(record, payload.get("id"), "handoff"),
        "terminal_hand_off_resolved" => clear_ask(record, payload.get("id"), "terminal"),
        "document_hand_off_resolved" => clear_ask(record, payload.get("id"), "doc"),
        "settings_write_resolved" => clear_ask(record, payload.get("id"), "settings"),
        "vault_ask_resolved" => clear_ask(record, payload.get("id"), "vault"),
        // **A take is never folded here.** It belongs to the connection that
        // started it - the wire's own composer says so ("no take and no
        // notice") - so a record has no place for one and the page's own
        // fold, off the forwarded frames, is the only place one lives. The
        // `dictate_*` variants therefore touch nothing on this side.
        //
        // The turn's own end, for whichever of the three ways the core says
        // it. All three settle the turn; only `turn_error` reaches the wire
        // today.
        "turn_complete" | "turn_cancelled" | "turn_error" => settled(record),
        // **A new arm here belongs in `rebuilt_by_record` and its test too**
        // when the record rebuilds its page effect; an arm whose page effect
        // the record does not rebuild is excluded there and named.
        _ => false,
    }
}

/// A field set only when it differs, so a re-delivered frame is not news.
fn set(record: &mut Map<String, Value>, field: &str, value: impl Into<Value>) -> bool {
    let value: Value = value.into();
    if record.get(field) == Some(&value) {
        return false;
    }
    record.insert(field.to_owned(), value);
    true
}

fn array(value: Option<&Value>) -> Vec<Value> {
    value.and_then(Value::as_array).cloned().unwrap_or_default()
}

/// The pile as the record's own shape carries it: `state.queue`, oldest
/// first. **The read path for a page re-read is that field alone**, so the
/// fold writes here and never at the record's top level, where nothing looks
/// (the wire nests it under `state`, and `sessionFrom` reads only there).
fn queue_of(record: &Map<String, Value>) -> Vec<Value> {
    record
        .get("state")
        .and_then(Value::as_object)
        .and_then(|state| state.get("queue"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn set_queue(record: &mut Map<String, Value>, rows: Vec<Value>) {
    let state = record.entry("state".to_owned()).or_insert_with(|| json!({}));
    if let Some(state) = state.as_object_mut() {
        state.insert("queue".to_owned(), Value::Array(rows));
    }
}

/// A finite number, or null for anything else - the update carries both
/// context halves as `Option`, and a present-but-unreadable one is a fact the
/// record keeps as null rather than the old value.
fn number_or_null(value: &Value) -> Value {
    if value.is_number() { value.clone() } else { Value::Null }
}

/// One of `known`, when the payload named one this build knows.
fn known(value: Option<&Value>, known: &[&str]) -> Option<String> {
    let value = value?.as_str()?;
    known.contains(&value).then(|| value.to_owned())
}

/// One frame into the turn it belongs to - the record's own arm of the
/// server's fold.
///
/// **This differs from the chat's fold deliberately, and `apply.ts` names
/// where**: with no turn held, every frame opens one here; mid-turn, a
/// queued prompt opens its own turn here where the chat joins it to the row
/// above. The only frames that can open a turn in this record are a person's
/// own words (`user`), and only when they carry something that draws - which
/// is what keeps a tool result riding its call's turn rather than opening
/// one.
fn append_frame(turns: &mut Value, message: &Value) -> bool {
    let Some(turns) = turns.as_array_mut() else { return false };
    let opens = match turns.last() {
        None => true,
        Some(_) => !is_system(message) && opens_a_turn(message),
    };
    if opens {
        turns.push(json!({ "key": null, "messages": [message] }));
        return true;
    }
    if let Some(last) = turns.last_mut()
        && let Some(messages) = last.get_mut("messages").and_then(Value::as_array_mut)
    {
        messages.push(message.clone());
        return true;
    }
    false
}

fn is_system(message: &Value) -> bool {
    message.get("type").and_then(Value::as_str) == Some("system")
}

/// Whether a frame opens a turn of its own rather than joining the live one:
/// what a person said, and only where the frame draws.
///
/// **The draw test is an approximation of the chat fold, which stays TS by
/// decision** - `apply.ts` asks `fold([message]).length > 0` - and it carries
/// the cases the fold's own comments name: a call's result arrives in a user
/// frame and draws nothing on its own (which is what holds a call and the
/// frames that update it in one turn), the launch terminal's local-command
/// family is a decided ignore that draws nothing at all, a dispatched agent's
/// frames are not this conversation (`units.ts`'s `isDispatched` - the wire
/// spells no dispatch as null), and a frame whose content is not an array of
/// blocks has none to read. Everything else a person's frame carries - words,
/// a picture, a notice the harness sends, a frame a later CLI adds - draws.
fn opens_a_turn(message: &Value) -> bool {
    if message.get("type").and_then(Value::as_str) != Some("user") {
        return false;
    }
    if message
        .get("parent_tool_use_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.trim().is_empty())
    {
        return false;
    }
    match message.get("message").and_then(|msg| msg.get("content")) {
        Some(Value::Array(blocks)) => blocks.iter().any(draws),
        _ => false,
    }
}

/// Whether one content block draws anything in the chat fold: the two arms
/// above, at the block's own grain.
fn draws(block: &Value) -> bool {
    match block.get("type").and_then(Value::as_str) {
        Some("tool_result") => false,
        Some("text") => {
            block.get("text").and_then(Value::as_str).is_none_or(|text| !is_local_command(text))
        }
        _ => true,
    }
}

/// The launch terminal's local-command family, which the chat filters as a
/// decided ignore (`units.ts`'s `isLocalCommand`, the same four heads).
fn is_local_command(text: &str) -> bool {
    let held = text.trim_start();
    held.starts_with("<local-command-caveat>")
        || held.starts_with("<local-command-stdout>")
        || held.starts_with("<command-name>")
        || held.starts_with("<command-message>")
}

/// What a frame says about the header: the turn, the mode and the model.
/// `init` is the frame a turn opens with, and the CLI re-fires it at the head
/// of every one.
fn header_from(header: &mut Value, message: &Value) -> bool {
    let Some(header) = header.as_object_mut() else { return false };
    let mut moved = false;
    let held = header.get("turn_in_flight").and_then(Value::as_bool).unwrap_or(false);
    let turn = in_flight_of(held, message);
    if turn != held {
        header.insert("turn_in_flight".to_owned(), json!(turn));
        moved = true;
    }
    let opens = message.get("type").and_then(Value::as_str) == Some("system")
        && message.get("subtype").and_then(Value::as_str) == Some("init");
    if opens {
        if let Some(mode) = known(message.get("permissionMode"), &MODES)
            && header.get("permission_mode") != Some(&Value::String(mode.clone()))
        {
            header.insert("permission_mode".to_owned(), Value::String(mode));
            moved = true;
        }
        if let Some(id) = message.get("model").and_then(Value::as_str).map(str::trim)
            && !id.is_empty()
        {
            let current =
                header.get("model").and_then(|m| m.get("resolved_id")).and_then(Value::as_str);
            if current != Some(id) {
                // A frame naming the model the session is already on changes
                // nothing (the server's own `reconcile_model_from_init`).
                let listed =
                    header.get("available_models").and_then(Value::as_array).and_then(|rows| {
                        rows.iter().find(|row| row.get("id").and_then(Value::as_str) == Some(id))
                    });
                let display = listed
                    .and_then(|row| row.get("display_name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                header.insert(
                    "model".to_owned(),
                    json!({ "resolved_id": id, "display_name_long": display }),
                );
                moved = true;
            }
        }
    }
    moved
}

/// What a frame says about a turn being in flight: the rising edge is the
/// frame a turn opens with, the falling edges are its result and the error
/// the CLI gives up with. One rule, read by both folds.
fn in_flight_of(held: bool, message: &Value) -> bool {
    match message.get("type").and_then(Value::as_str) {
        Some("result" | "error") => false,
        Some("system") if message.get("subtype").and_then(Value::as_str) == Some("init") => true,
        _ => held,
    }
}

/// The compaction a status frame announces and the null that clears it.
///
/// **A handoff outranks a compaction**, the precedence `apply.ts` and the
/// wire's own fold both keep: this may only raise `machine` from idle, so a
/// status frame cannot hand the composer back under a handoff that owns the
/// seat.
///
/// **The old `compacting` key is left where it is.** A page treats a record
/// that carries `machine` as authoritative, so a v15 server's key beside a
/// key this mirror wrote cannot disagree with it.
fn machine_of(composer: &mut Value, message: &Value) -> bool {
    if message.get("type").and_then(Value::as_str) != Some("system")
        || message.get("subtype").and_then(Value::as_str) != Some("status")
    {
        return false;
    }
    let Some(composer) = composer.as_object_mut() else { return false };
    let held = composer.get("machine").and_then(Value::as_str).map(str::to_owned);
    match message.get("status") {
        Some(Value::String(status)) if status == "compacting" && held.is_none() => {
            composer.insert("machine".to_owned(), json!("compacting"));
            true
        }
        Some(Value::Null) if held.as_deref() == Some("compacting") => {
            composer.insert("machine".to_owned(), Value::Null);
            true
        }
        _ => false,
    }
}

/// The record with the turn settled, or unchanged when it already was.
fn settled(record: &mut Map<String, Value>) -> bool {
    let Some(header) = record.get_mut("header").and_then(Value::as_object_mut) else {
        return false;
    };
    if header.get("turn_in_flight").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    header.insert("turn_in_flight".to_owned(), json!(false));
    true
}

/// The prompt a seat is parked on, placed by the rule every hop keeps: a
/// draft leads the queue, and everything else waits oldest first. A frame
/// carrying an ask the record already holds is not a second ask.
fn parked(record: &mut Map<String, Value>, kind: &str, request: Option<&Value>) -> bool {
    let Some(request) = request else { return false };
    let ask = json!({ "kind": kind, "request": request });
    let key = ask_key(&ask);
    let mut asks = array(record.get("pending_asks"));
    if let Some(key) = &key
        && let Some(at) =
            asks.iter().position(|waiting| ask_key(waiting).as_deref() == Some(key.as_str()))
    {
        // A restamped frame (a vault card after another call unlocked) updates
        // the ask in place; its position is the arrival order the core reports.
        asks[at] = ask;
        record.insert("pending_asks".to_owned(), Value::Array(asks));
        return true;
    }
    let leads = kind == "slack_draft"
        || kind == "browser_hand_off"
        || kind == "document_hand_off"
        || kind == "settings_write"
        || kind == "vault"
        || kind == "vault_batch";
    if leads {
        // Behind the leaders already there, ahead of everything else.
        let first_other = asks
            .iter()
            .position(|waiting| {
                let name = waiting.get("kind").and_then(Value::as_str).unwrap_or_default();
                name != "slack_draft"
                    && name != "browser_hand_off"
                    && name != "document_hand_off"
                    && name != "settings_write"
                    && name != "vault"
                    && name != "vault_batch"
            })
            .unwrap_or(asks.len());
        asks.insert(first_other, ask);
    } else {
        asks.push(ask);
    }
    record.insert("pending_asks".to_owned(), Value::Array(asks));
    true
}

/// The key an ask is held under: the call, and the round for a question. A
/// draft and a hand-off are each answered by their own id.
fn ask_key(ask: &Value) -> Option<String> {
    let kind = ask.get("kind").and_then(Value::as_str)?;
    let request = ask.get("request").unwrap_or(&Value::Null);
    if kind == "slack_draft" {
        return request.get("id").and_then(Value::as_str).map(|id| format!("slack:{id}"));
    }
    if kind == "browser_hand_off" {
        return request.get("id").and_then(Value::as_str).map(|id| format!("handoff:{id}"));
    }
    if kind == "terminal_hand_off" {
        return request.get("id").and_then(Value::as_str).map(|id| format!("terminal:{id}"));
    }
    if kind == "document_hand_off" {
        return request.get("id").and_then(Value::as_str).map(|id| format!("doc:{id}"));
    }
    if kind == "settings_write" {
        return request.get("id").and_then(Value::as_str).map(|id| format!("settings:{id}"));
    }
    if kind == "vault" || kind == "vault_batch" {
        return request.get("id").and_then(Value::as_str).map(|id| format!("vault:{id}"));
    }
    let id = ask_tool_id(ask)?;
    Some(if kind == "question" {
        // A question's frames always name a round; one that did not is keyed
        // apart rather than folded onto round 0, which is the TS side's
        // `String(index-or-null)`.
        let round = ask_index(ask).map_or_else(|| "null".to_owned(), |at| at.to_string());
        format!("question:{id}:{round}")
    } else {
        format!("permission:{id}")
    })
}

/// The tool call a parked ask waits on.
fn ask_tool_id(ask: &Value) -> Option<String> {
    ask.get("request")?.get("tool_call")?.get("tool_call_id")?.as_str().map(str::to_owned)
}

/// The round a parked question asks, or None.
fn ask_index(ask: &Value) -> Option<u64> {
    ask.get("request")?.get("question_index")?.as_u64()
}

/// Clear a parked ask by the id its own resolution names.
fn clear_ask(record: &mut Map<String, Value>, id: Option<&Value>, prefix: &str) -> bool {
    let Some(id) = id.and_then(Value::as_str) else { return false };
    let wanted = format!("{prefix}:{id}");
    let asks = array(record.get("pending_asks"));
    let remaining: Vec<Value> = asks
        .iter()
        .filter(|ask| ask_key(ask).as_deref() != Some(wanted.as_str()))
        .cloned()
        .collect();
    if remaining.len() == asks.len() {
        return false;
    }
    record.insert("pending_asks".to_owned(), Value::Array(remaining));
    true
}

/// Ask the core for a subject afresh: the read a REPLACES update needs. The
/// subscription is given up and taken again, which is what makes the core
/// answer with a snapshot rather than a delta. **The declaration is the
/// caller's**: a refresh with flags of its own would escalate a seat watched
/// without them, and the core parks turns on whatever answered.
pub fn refresh(
    socket: &Socket,
    subject: &Value,
    answering: bool,
    review: bool,
    origin: AskOrigin,
) -> u64 {
    socket.unsubscribe(subject.clone());
    socket.subscribe_with_origin(subject.clone(), answering, review, origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seat() -> Value {
        json!({ "session": { "org": "Busytools", "project": "forge", "label": "orchestrator" } })
    }

    fn record() -> Value {
        json!({
            "header": { "turn_in_flight": false, "context": { "percent": 0.1, "max_tokens": 1000 } },
            "conversation": { "turns": [], "compaction_count": 0 },
            "composer": { "machine": null },
            "state": { "queue": [] },
            "pending_asks": [],
        })
    }

    fn open() -> Records {
        let mut records = Records::new();
        records.snapshot(&seat(), record());
        records
    }

    fn key() -> &'static str {
        "session:Busytools\u{0}forge\u{0}orchestrator"
    }

    /// **The board's key mirrors the page's**, NUL-joined org and name, so
    /// the shell holds one watch per project rather than one for them all.
    #[test]
    fn a_board_subject_has_its_own_key() {
        let board = json!({ "board": { "org": "Busytools", "name": "forge" } });
        assert_eq!(subject_key(&board), "board:Busytools\u{0}forge");
        assert_ne!(subject_key(&board), subject_key(&seat()));
    }

    fn held(records: &Records) -> Value {
        records.read(key()).expect("held").expect("ready").clone()
    }

    fn update(payload: Value) -> Value {
        let mut update = Map::new();
        update.insert("chat_appended".to_owned(), payload);
        update.into()
    }

    fn seated(variant: &str, mut payload: Value) -> Value {
        payload["key"] = seat()["session"].clone();
        let mut update = Map::new();
        update.insert(variant.to_owned(), payload);
        Value::Object(update)
    }

    fn words(text: &str) -> Value {
        json!({ "type": "user", "message": { "content": [{ "type": "text", "text": text }] } })
    }

    /// **Only what this side reads is copied.** The home roster is read by
    /// the ask rule, so it is held; the usage, board and models snapshots are
    /// asked for again, so they are not - the shell kept a second copy of
    /// every catalogue the page reads and never read one back.
    #[test]
    fn a_snapshot_is_held_only_for_a_subject_this_side_reads() {
        let mut records = Records::new();
        records.snapshot(&json!("home"), json!({ "agents": [] }));
        records.snapshot(&json!("usage"), json!({ "total": 1 }));
        records.snapshot(&json!("board"), json!({ "rows": [] }));
        assert!(records.read("home").is_some(), "the home is the ask rule's own read");
        assert!(records.read("usage").is_none(), "the usage page is asked for again");
        assert!(records.read("board").is_none(), "and so is the board");
        records.refuse("home", "no roster");
        assert!(records.read("home").is_some(), "a non-seat refusal does not replace the roster");

        records.snapshot(&seat(), record());
        assert!(records.read(key()).is_some(), "a seat's record is the mirror's own");
    }

    /// **A fresh snapshot reports the seat's run verdict.** The first answer,
    /// a normal advance and an equal count leave the run alone; a changed
    /// occupant (`header.session_id`, missing and null both reading as none)
    /// or a same-occupant lowering is a new run; a non-seat subject never
    /// changes one. A folded seal is the bridge's own run bump, not this
    /// fold's: a fresh answer after a `connected` frame at the same occupant
    /// is an ordinary write.
    #[test]
    fn adopt_snapshot_marks_run_changes_on_a_fresh_answer() {
        let mut records = Records::new();
        let first = json!({ "header": { "session_id": "a", "seq": 5 } });
        assert_eq!(
            records.adopt_snapshot(&seat(), first, true),
            (true, false),
            "the first snapshot is not a run change"
        );

        let ahead = json!({ "header": { "session_id": "a", "seq": 8 } });
        assert_eq!(
            records.adopt_snapshot(&seat(), ahead, true),
            (true, false),
            "a normal advance is not a run change"
        );

        let lower = json!({ "header": { "session_id": "a", "seq": 3 } });
        assert_eq!(
            records.adopt_snapshot(&seat(), lower, true),
            (true, true),
            "a same-epoch lowering is a restart"
        );

        let equal = json!({ "header": { "session_id": "a", "seq": 3 } });
        assert_eq!(
            records.adopt_snapshot(&seat(), equal, true),
            (true, false),
            "an equal count is not a lowering"
        );

        assert_eq!(
            records.apply(&seated("spawning", json!({}))),
            vec![key().to_owned()],
            "a spawning frame still asks for a fresh read"
        );
        let after_spawn = json!({ "header": { "session_id": "a", "seq": 4 } });
        assert_eq!(
            records.adopt_snapshot(&seat(), after_spawn, true),
            (true, false),
            "spawning names no occupant and changes no run"
        );

        assert_eq!(
            records.apply(&seated("connected", json!({ "session_id": "a" }))),
            vec![key().to_owned()],
            "a connected seal asks for a fresh read"
        );
        let sealed = json!({ "header": { "session_id": "a", "seq": 5 } });
        assert_eq!(
            records.adopt_snapshot(&seat(), sealed, true),
            (true, false),
            "a fresh answer after a seal at the same occupant is an ordinary write"
        );

        assert_eq!(
            records.apply(&seated("session_replaced", json!({ "session_id": "a" }))),
            vec![key().to_owned()],
            "a session_replaced seal asks for a fresh read"
        );

        let changed = json!({ "header": { "session_id": "b", "seq": 9 } });
        assert_eq!(
            records.adopt_snapshot(&seat(), changed, true),
            (true, true),
            "a changed epoch is a run change"
        );

        let absent = json!({ "header": { "seq": 10 } });
        assert_eq!(
            records.adopt_snapshot(&seat(), absent, true),
            (true, true),
            "a missing epoch reads as none and differs from the held one"
        );

        let null = json!({ "header": { "session_id": null, "seq": 11 } });
        assert_eq!(
            records.adopt_snapshot(&seat(), null, true),
            (true, false),
            "missing and null are the same None epoch"
        );

        assert_eq!(
            records.adopt_snapshot(&json!("home"), json!({ "header": { "seq": 5 } }), true),
            (false, false),
            "a non-seat subject never changes a run"
        );
        assert_eq!(
            records.adopt_snapshot(&json!("home"), json!({ "header": { "seq": 1 } }), true),
            (false, false),
            "a lowered non-seat count is not a run change either"
        );
    }

    /// **A stale answer keeps the folded record and takes the four read-only
    /// slices.** Frames folded after the answer was encoded are not in it, so
    /// the record stays; the slices that move without seat frames are taken
    /// when the answer names the same occupant, and never across an epoch.
    #[test]
    fn a_stale_answer_keeps_the_folded_record_and_takes_the_read_only_slices() {
        let mut records = Records::new();
        let seed = json!({
            "header": { "session_id": "a", "seq": 2 },
            "conversation": { "turns": [] },
            "composer": { "machine": null },
            "diff": { "old": true },
        });
        assert_eq!(records.adopt_snapshot(&seat(), seed, true), (true, false));
        let frame = update(json!({ "msg": words("hi"), "key": seat()["session"] }));
        records.apply(&frame);
        records.reached(&frame, 5, 3);
        assert_eq!(held(&records)["header"]["seq"], json!(8), "the fold outran the answer");

        let stale = json!({
            "header": { "session_id": "a", "seq": 4 },
            "conversation": { "turns": ["stale"] },
            "composer": { "machine": { "name": "stale" } },
            "diff": { "fresh": true },
            "reviews": { "r": 1 },
            "tree_reviews": { "t": 1 },
            "resume_sessions": [1],
        });
        assert_eq!(
            records.adopt_snapshot(&seat(), stale, false),
            (false, false),
            "a stale answer writes no record and changes no run"
        );
        let kept = held(&records);
        assert_eq!(kept["header"]["seq"], json!(8), "the folded count stands: {kept}");
        assert_eq!(
            kept["conversation"]["turns"][0]["messages"][0]["message"]["content"][0]["text"],
            json!("hi"),
            "the folded conversation stands: {kept}"
        );
        assert_eq!(
            kept["composer"]["machine"],
            Value::Null,
            "the composer is not one of the read-only slices: {kept}"
        );
        assert_eq!(kept["diff"], json!({ "fresh": true }), "the diff slice is taken: {kept}");
        assert_eq!(kept["reviews"], json!({ "r": 1 }), "the reviews slice is taken: {kept}");
        assert_eq!(kept["tree_reviews"], json!({ "t": 1 }), "{kept}");
        assert_eq!(kept["resume_sessions"], json!([1]), "{kept}");

        // A stale answer for another occupant takes nothing.
        let other = json!({
            "header": { "session_id": "b", "seq": 9 },
            "diff": { "other": true },
        });
        assert_eq!(records.adopt_snapshot(&seat(), other, false), (false, false));
        assert_eq!(
            held(&records)["diff"],
            json!({ "fresh": true }),
            "an epoch-crossing stale answer takes no slice"
        );

        // A fresh answer writes whole and reports the run change.
        let fresh = json!({ "header": { "session_id": "b", "seq": 9 }, "diff": { "new": true } });
        assert_eq!(records.adopt_snapshot(&seat(), fresh, true), (true, true));
        assert_eq!(held(&records)["diff"], json!({ "new": true }), "a fresh answer replaces");
        assert_eq!(held(&records)["header"]["session_id"], json!("b"));
    }

    /// **A release forgets the held record**, so the next fresh answer for
    /// the seat starts from scratch and changes no run.
    #[test]
    fn a_release_forgets_the_held_record() {
        let mut records = open();
        records.adopt_snapshot(&seat(), json!({ "header": { "session_id": "a", "seq": 1 } }), true);
        records.release(key());
        assert_eq!(
            records.adopt_snapshot(
                &seat(),
                json!({ "header": { "session_id": "b", "seq": 1 } }),
                true
            ),
            (true, false),
            "a released seat's next snapshot is a first snapshot"
        );
    }

    /// A snapshot is what a reader gets, and a seat update patches it in
    /// place - the record is the server's shape, held.
    #[test]
    fn a_snapshot_reads_back_and_an_update_patches_it() {
        let mut records = open();
        records.apply(&seated("context_usage_snapshot", json!({ "percentage": 0.42 })));
        assert_eq!(
            held(&records)["header"]["context"]["percent"],
            json!(0.42),
            "the update's name is read into the record's"
        );
    }

    /// A project row, as the record carries it: the identity pair plus the
    /// fields the entry is not keyed on, so an id that took the whole row
    /// would not match the patch's bare pair.
    fn project(org: &str, name: &str) -> Value {
        json!({ "project": { "org": org, "name": name }, "sessions": [] })
    }

    /// **The home's lists cross as id-addressed entries, and the held
    /// roster folds them where they stand.** A top-level merge would replace
    /// the roster with the patch's own entries, so the copy the ask rule
    /// reads would hold `{op, id, record}` objects where rows belong.
    /// **Each list keeps a row no entry names, sitting after a moved one**,
    /// so a fold that rebuilds the list from the patch's records - the
    /// failure that drops a project whose waits the rule then cannot raise -
    /// is told apart from one that merges into the list it holds.
    #[test]
    fn a_home_patch_folds_its_lists_by_id() {
        let slot = |label: &str| json!({ "org": "Busytools", "project": "forge", "label": label });
        let mut records = Records::new();
        records.snapshot(
            &json!("home"),
            json!({
                "boot_id": "run-1",
                "projects": [
                    project("Busytools", "forge"),
                    project("Busytools", "alpha"),
                    project("Busytools", "other"),
                ],
                "agents": [
                    { "slot": slot("w1"), "pending": null, "pending_seq": 0 },
                    { "slot": slot("a1"), "pending": null, "pending_seq": 0 },
                    { "slot": slot("w2"), "pending": null, "pending_seq": 0 },
                ],
                "fleet": [
                    { "project": "forge", "attention": [] },
                    { "project": "alpha", "attention": [] },
                    { "project": "other", "attention": [] },
                ],
                "unseen": [slot("w9")],
            }),
        );
        let applied = records.patch(
            &json!("home"),
            &json!({
                "projects": [
                    {
                        "op": "set",
                        "id": { "org": "Busytools", "name": "forge" },
                        "record": { "project": { "org": "Busytools", "name": "forge" }, "chip": "busy" },
                    },
                    {
                        "op": "set",
                        "id": { "org": "Busytools", "name": "third" },
                        "record": project("Busytools", "third"),
                    },
                    { "op": "removed", "id": { "org": "Busytools", "name": "other" } },
                ],
                "agents": [
                    {
                        "op": "set",
                        "id": slot("w1"),
                        "record": { "slot": slot("w1"), "pending": "question", "pending_seq": 1 },
                    },
                    { "op": "removed", "id": slot("w2") },
                    {
                        "op": "set",
                        "id": slot("w3"),
                        "record": { "slot": slot("w3"), "pending": "permission", "pending_seq": 1 },
                    },
                ],
                "fleet": [
                    {
                        "op": "set",
                        "id": "forge",
                        "record": { "project": "forge", "attention": [{ "task": "t1" }] },
                    },
                    { "op": "removed", "id": "other" },
                ],
                "boot_id": "run-2",
            }),
        );
        assert!(applied, "a patch of the shapes the server writes is applied");
        let home = |records: &Records| records.read("home").expect("held").expect("ready").clone();
        let seen = home(&records);

        let projects = seen["projects"].as_array().expect("projects");
        assert_eq!(projects.len(), 3, "one replaced, one removed, one appended");
        assert_eq!(
            projects[0]["project"]["name"],
            json!("forge"),
            "the set project keeps its place"
        );
        assert_eq!(projects[0]["chip"], json!("busy"), "and takes the record's fields");
        assert_eq!(
            projects[1]["project"]["name"],
            json!("alpha"),
            "the project no entry named stays at its index"
        );
        assert_eq!(projects[1]["sessions"], json!([]), "and keeps its own fields");
        assert_eq!(
            projects[2]["project"]["name"],
            json!("third"),
            "an identity the roster did not hold appends"
        );

        let agents = seen["agents"].as_array().expect("agents");
        assert_eq!(agents.len(), 3, "one replaced, one removed, one appended");
        assert_eq!(agents[0]["slot"]["label"], json!("w1"), "the set entry keeps its place");
        assert_eq!(agents[0]["pending"], json!("question"), "and takes the record's fields");
        assert_eq!(
            agents[1]["slot"]["label"],
            json!("a1"),
            "the seat no entry named stays at its index"
        );
        assert_eq!(
            agents[2]["slot"]["label"],
            json!("w3"),
            "an id the roster did not hold appends"
        );

        let fleet = seen["fleet"].as_array().expect("fleet");
        assert_eq!(fleet.len(), 2, "the removed project's row is gone");
        assert_eq!(fleet[0]["project"], json!("forge"), "and the set one keeps its place");
        assert_eq!(fleet[0]["attention"][0]["task"], json!("t1"), "with the record's fields");
        assert_eq!(
            fleet[1]["project"],
            json!("alpha"),
            "the project no entry named stays at its index"
        );

        assert_eq!(seen["boot_id"], json!("run-2"), "a whole field is replaced");
        assert_eq!(
            seen["unseen"],
            json!([slot("w9")]),
            "and one the patch did not name keeps its value"
        );
    }

    /// **A patch is folded whole or not at all.** A valid entry ahead of an
    /// unreadable one must not leave the list it touched half-applied: the
    /// caller answers a refusal with one whole read, and a half-fold would
    /// stand beside that read until it landed.
    #[test]
    fn a_home_patch_that_cannot_be_folded_leaves_every_list_as_it_stood() {
        let slot = |label: &str| json!({ "org": "Busytools", "project": "forge", "label": label });
        let mut records = Records::new();
        records.snapshot(
            &json!("home"),
            json!({
                "boot_id": "run-1",
                "agents": [{ "slot": slot("w1"), "pending": null, "pending_seq": 0 }],
                "fleet": [{ "project": "forge", "attention": [] }],
                "projects": [project("Busytools", "forge")],
            }),
        );
        assert!(
            !records.patch(
                &json!("home"),
                &json!({
                    "agents": [{
                        "op": "set",
                        "id": slot("w1"),
                        "record": { "slot": slot("w1"), "pending": "question", "pending_seq": 1 },
                    }],
                    "fleet": [{ "op": "weird", "id": "forge" }],
                }),
            ),
            "the unreadable field refuses the whole patch",
        );
        let seen = records.read("home").expect("held").expect("ready");
        assert_eq!(seen["agents"][0]["pending"], Value::Null, "the valid entry was not applied");
        assert_eq!(seen["agents"][0]["pending_seq"], json!(0));
        assert_eq!(seen["fleet"][0]["attention"], json!([]), "and the invalid list is untouched");
    }

    /// **The machine turn the core announces reaches the mirror.** A window
    /// hidden through a handoff comes back with its composer already stood
    /// down, which is the whole reason the mirror keeps the record.
    #[test]
    fn a_machine_turn_folds_into_the_mirror() {
        let mut records = open();

        records.apply(&seated("machine_turn", json!({ "machine": "handoff" })));
        assert_eq!(
            held(&records)["composer"]["machine"],
            json!("handoff"),
            "the handoff stands the box down"
        );

        records.apply(&seated("machine_turn", json!({ "machine": null })));
        assert_eq!(
            held(&records)["composer"]["machine"],
            Value::Null,
            "and its end hands the seat back"
        );
    }

    /// **A status frame may raise the compaction from idle only.** A handoff
    /// outranks it, as it does in `apply.ts` and in the record's own fold.
    #[test]
    fn a_status_frame_does_not_displace_a_handoff() {
        let mut records = open();
        records.apply(&seated("machine_turn", json!({ "machine": "handoff" })));

        records.apply(&update(json!({
            "msg": { "type": "system", "subtype": "status", "status": "compacting" },
            "key": seat()["session"],
        })));

        assert_eq!(
            held(&records)["composer"]["machine"],
            json!("handoff"),
            "the compaction is not the state under a handoff"
        );
    }

    /// A person's words open a turn; a tool result and a sub-agent's frame
    /// ride the turn they belong to rather than opening one of their own.
    #[test]
    fn a_person_s_words_open_turns_and_a_frame_that_draws_nothing_joins_one() {
        let mut records = open();
        records.apply(&update(json!({ "msg": words("hi"), "key": seat()["session"] })));
        let answer = json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "content": "ok" }] } });
        records.apply(&update(json!({ "msg": answer, "key": seat()["session"] })));
        let dispatched = json!({
            "type": "user",
            "parent_tool_use_id": "toolu_1",
            "message": { "content": [{ "type": "text", "text": "a sub-agent's own words" }] },
        });
        records.apply(&update(json!({ "msg": dispatched, "key": seat()["session"] })));
        // The launch terminal's typing is a decided ignore: a frame whose
        // only block is a local command draws nothing and opens no turn.
        let local = json!({
            "type": "user",
            "message": { "content": [{ "type": "text", "text": "<command-name>/clear</command-name>" }] },
        });
        records.apply(&update(json!({ "msg": local, "key": seat()["session"] })));
        // The next person's words are a turn of their own.
        records.apply(&update(json!({ "msg": words("and again"), "key": seat()["session"] })));
        let seen = held(&records);
        let turns = seen["conversation"]["turns"].as_array().expect("turns");
        assert_eq!(turns.len(), 2, "two turns: the words opened two, nothing else split the first");
        assert_eq!(
            turns[0]["messages"].as_array().expect("messages").len(),
            4,
            "the result, the sub-agent's frame and the local command joined"
        );
    }

    /// The turn's own end settles the in-flight flag - all three ways the
    /// core says it.
    #[test]
    fn a_result_settles_the_turn() {
        let mut records = open();
        records.apply(&update(
            json!({ "msg": { "type": "system", "subtype": "init" }, "key": seat()["session"] }),
        ));
        assert_eq!(held(&records)["header"]["turn_in_flight"], json!(true), "init opens a turn");
        records.apply(&seated("turn_complete", json!({})));
        assert_eq!(held(&records)["header"]["turn_in_flight"], json!(false));
    }

    /// A draft leads the queue and a question waits behind it - the ordering
    /// every hop keeps (#1717's rule).
    #[test]
    fn a_draft_leads_and_a_question_waits_behind() {
        let mut records = open();
        let question = json!({ "tool_call": { "tool_call_id": "t1" }, "question_index": 0 });
        records.apply(&seated("question_request", json!({ "request": question })));
        let draft = json!({ "id": "d1", "channel": "#x", "text": "hey" });
        records.apply(&seated("slack_post_pending", json!({ "draft": draft })));
        let seen = held(&records);
        let asks = seen["pending_asks"].as_array().expect("asks");
        assert_eq!(asks[0]["kind"], json!("slack_draft"), "the draft leads");
        assert_eq!(asks[1]["kind"], json!("question"));
    }

    /// A held vault call parks by its own id and leads, like every ask the
    /// core holds in its own registry; its resolution clears only the one it
    /// names.
    #[test]
    fn a_vault_call_leads_and_clears_by_its_id() {
        let mut records = open();
        let question = json!({ "tool_call": { "tool_call_id": "t1" }, "question_index": 0 });
        records.apply(&seated("question_request", json!({ "request": question })));
        let draft = json!({
            "id": "v1",
            "tool": "vault_get",
            "summary": "read the password for 'bank'",
            "needs_unlock": true
        });
        records.apply(&seated("vault_ask_pending", json!({ "draft": draft })));
        let asks = held(&records)["pending_asks"].as_array().expect("asks").clone();
        assert_eq!(asks[0]["kind"], json!("vault"), "the call leads");
        assert_eq!(asks[1]["kind"], json!("question"));

        records.apply(&seated("vault_ask_resolved", json!({ "id": "v2" })));
        assert_eq!(
            held(&records)["pending_asks"].as_array().expect("asks").len(),
            2,
            "another call's resolution leaves this one parked"
        );
        records.apply(&seated("vault_ask_resolved", json!({ "id": "v1" })));
        let asks = held(&records)["pending_asks"].as_array().expect("asks").clone();
        assert_eq!(asks.len(), 1, "its own resolution clears it");
        assert_eq!(asks[0]["kind"], json!("question"));
    }

    /// A held vault batch parks under its own kind, leads like a single
    /// vault call, and is keyed and cleared on the shared `vault:` prefix.
    #[test]
    fn a_vault_batch_leads_and_clears_by_its_id() {
        let mut records = open();
        let question = json!({ "tool_call": { "tool_call_id": "t1" }, "question_index": 0 });
        records.apply(&seated("question_request", json!({ "request": question })));
        let draft = json!({
            "id": "vb1",
            "summary": "2 vault actions, applied in order",
            "actions": [
                { "tool": "vault__trash", "summary": "move 'old forum' to the trash" }
            ],
            "needs_unlock": true
        });
        records.apply(&seated("vault_batch_ask_pending", json!({ "draft": draft })));
        let asks = held(&records)["pending_asks"].as_array().expect("asks").clone();
        assert_eq!(asks[0]["kind"], json!("vault_batch"), "the batch leads");
        assert_eq!(asks[1]["kind"], json!("question"));

        records.apply(&seated("vault_ask_resolved", json!({ "id": "vb2" })));
        assert_eq!(
            held(&records)["pending_asks"].as_array().expect("asks").len(),
            2,
            "another id's resolution leaves this batch parked"
        );
        records.apply(&seated("vault_ask_resolved", json!({ "id": "vb1" })));
        let asks = held(&records)["pending_asks"].as_array().expect("asks").clone();
        assert_eq!(asks.len(), 1, "its own resolution clears it");
        assert_eq!(asks[0]["kind"], json!("question"));
    }

    /// A restamped frame for a vault call already parked updates it in place:
    /// another call's unlock makes every other card an ordinary approve card,
    /// and the record must not keep demanding the password. The same rule
    /// holds for a held vault batch.
    #[test]
    fn a_restamped_vault_call_updates_in_place() {
        let mut records = open();
        let draft = json!({
            "id": "v1",
            "tool": "vault_get",
            "summary": "read the password for 'bank'",
            "needs_unlock": true
        });
        records.apply(&seated("vault_ask_pending", json!({ "draft": draft })));
        let restamped = json!({
            "id": "v1",
            "tool": "vault_get",
            "summary": "read the password for 'bank'",
            "needs_unlock": false
        });
        records.apply(&seated("vault_ask_pending", json!({ "draft": restamped })));

        let asks = held(&records)["pending_asks"].as_array().expect("asks").clone();
        assert_eq!(asks.len(), 1, "the restamp does not park a second card");
        assert_eq!(asks[0]["request"]["needs_unlock"], json!(false), "the card re-bases");

        let batch = json!({
            "id": "vb1",
            "summary": "2 vault actions, applied in order",
            "actions": [
                { "tool": "vault__trash", "summary": "move 'old forum' to the trash" }
            ],
            "needs_unlock": true
        });
        records.apply(&seated("vault_batch_ask_pending", json!({ "draft": batch })));
        let batch_restamped = json!({
            "id": "vb1",
            "summary": "2 vault actions, applied in order",
            "actions": [
                { "tool": "vault__trash", "summary": "move 'old forum' to the trash" }
            ],
            "needs_unlock": false
        });
        records.apply(&seated("vault_batch_ask_pending", json!({ "draft": batch_restamped })));

        let asks = held(&records)["pending_asks"].as_array().expect("asks").clone();
        assert_eq!(asks.len(), 2, "the restamp does not park a second batch card");
        let parked = asks
            .iter()
            .find(|ask| ask["kind"] == json!("vault_batch"))
            .expect("the batch stays parked");
        assert_eq!(parked["request"]["needs_unlock"], json!(false), "the batch re-bases");
    }

    /// The round as well as the call: a resolution naming a later round does
    /// not clear the parked ask, and the one naming its own round does
    /// (the maintainer's live find, #1717).
    #[test]
    fn a_resolution_clears_only_the_round_it_names() {
        let mut records = open();
        let question = json!({ "tool_call": { "tool_call_id": "t1" }, "question_index": 1 });
        records.apply(&seated("question_request", json!({ "request": question })));
        // The previous round's resolution lands late: same call, round 0.
        records.apply(&seated(
            "pending_interaction_resolved",
            json!({ "tool_id": "t1", "question_index": 0 }),
        ));
        assert_eq!(
            held(&records)["pending_asks"].as_array().expect("asks").len(),
            1,
            "round 0 is not round 1"
        );
        // The resolution of the round it does name clears it.
        records.apply(&seated(
            "pending_interaction_resolved",
            json!({ "tool_id": "t1", "question_index": 1 }),
        ));
        assert!(held(&records)["pending_asks"].as_array().expect("asks").is_empty());
    }

    /// The prompt pile folds where the page reads it: `state.queue`, never
    /// the record's top level, and a state this build does not know leaves
    /// the row standing rather than dropping it on a parse miss.
    #[test]
    fn a_queued_prompt_folds_into_the_state_the_page_reads() {
        let mut records = open();
        records.apply(&seated(
            "prompt_queued",
            json!({ "uuid": "u1", "text": "do it", "source": "forge" }),
        ));
        let seen = held(&records);
        assert_eq!(
            seen["state"]["queue"].as_array().expect("queue").len(),
            1,
            "the pile is folded where the read path looks"
        );
        assert!(seen["queue"].is_null(), "and nothing is written where nothing reads");
        records.apply(&seated(
            "prompt_lifecycle",
            json!({ "uuid": "u1", "state": { "not_sent": { "reason": "the CLI cancelled it" } } }),
        ));
        assert_eq!(held(&records)["state"]["queue"].as_array().expect("queue").len(), 0);
        records.apply(&seated(
            "prompt_queued",
            json!({ "uuid": "u2", "text": "later", "source": "forge" }),
        ));
        records.apply(&seated("prompt_lifecycle", json!({ "uuid": "u2", "state": "queued" })));
        assert_eq!(
            held(&records)["state"]["queue"].as_array().expect("queue").len(),
            1,
            "a row the core still holds stays where the queue draws it"
        );
        records
            .apply(&seated("prompt_lifecycle", json!({ "uuid": "u2", "state": "something_new" })));
        assert_eq!(
            held(&records)["state"]["queue"].as_array().expect("queue").len(),
            1,
            "a shape this build does not know leaves the row standing"
        );
    }

    /// **A dead connection clears the pile and leaves the last row's ending
    /// line**, matching `apply.ts`: the row that never ran is drawn where the
    /// cards were, because the snapshot a returning page reads has no frame
    /// left to carry the line. An empty queue moves nothing.
    #[test]
    fn connection_failed_folds_the_last_rows_ending_line() {
        let mut records = open();
        records.apply(&seated(
            "prompt_queued",
            json!({ "uuid": "u1", "text": "one", "source": "you" }),
        ));
        records.apply(&seated(
            "prompt_queued",
            json!({ "uuid": "u2", "text": "two", "source": "forge" }),
        ));
        records.apply(&seated("connection_failed", json!({ "message": "gone" })));
        let seen = held(&records);
        assert_eq!(seen["state"]["queue"], json!([]), "the pile went: {seen}");
        assert_eq!(
            seen["state"]["queue_ended"],
            json!({
                "text": "two",
                "state": "not_sent",
                "reason": "the session ended before this prompt ran",
                "source": "forge",
            }),
            "the last row leaves its ending line: {seen}",
        );

        let mut empty = open();
        let before = empty.moved(key());
        empty.apply(&seated("connection_failed", json!({ "message": "gone" })));
        assert_eq!(empty.moved(key()), before, "an empty queue is not news");
        assert!(held(&empty)["state"].get("queue_ended").is_none(), "and writes no ending");
    }

    /// A REPLACES update is a fresh read, not a patch: the caller is told to
    /// ask again, and the record held now stays readable until the answer
    /// lands - never an empty seat.
    #[test]
    fn a_replaces_update_asks_for_a_read_and_keeps_the_record_readable() {
        let mut records = open();
        let refresh = records.apply(&seated("session_replaced", json!({})));
        assert_eq!(refresh, vec![key().to_owned()], "the seat is re-read");
        assert!(held(&records).is_object(), "the record stands until the snapshot lands");
    }

    /// **The fold records how far it has reached.** A returning page takes a
    /// catch-up copy only if its `header.seq` agrees with the stream it has
    /// drawn, so every folded frame advances it; a span advances by its whole
    /// run, and a REPLACES frame advances nothing because the read that
    /// answers it restarts the count.
    #[test]
    fn a_folded_frame_advances_the_number_the_record_carries() {
        let mut records = Records::new();
        records.snapshot(
            &seat(),
            json!({
                "header": { "turn_in_flight": false, "seq": 1 },
                "conversation": { "turns": [], "compaction_count": 0 },
            }),
        );
        let frame = update(json!({ "msg": words("hi"), "key": seat()["session"] }));
        records.apply(&frame);
        records.reached(&frame, 2, 1);
        assert_eq!(
            held(&records)["header"]["seq"],
            json!(3),
            "the copy says the next number the stream will bear",
        );

        let run = update(json!({ "msg": words("run"), "key": seat()["session"] }));
        records.reached(&run, 3, 4);
        assert_eq!(held(&records)["header"]["seq"], json!(7), "a span advances by its own length");

        let seal = seated("session_replaced", json!({}));
        records.reached(&seal, 9, 1);
        assert_eq!(
            held(&records)["header"]["seq"],
            json!(7),
            "a seal's number is the run it ends, not this record's",
        );
    }

    /// **The fold's number never walks back.** A replay, a repair or a
    /// re-delivery numbered inside a stretch the record already covered must
    /// leave the count where it was; stepping back would make the next
    /// catch-up read as stale to a page that has drawn further.
    #[test]
    fn the_folds_number_is_monotone() {
        let mut records = Records::new();
        records.snapshot(
            &seat(),
            json!({
                "header": { "turn_in_flight": false, "seq": 5 },
                "conversation": { "turns": [], "compaction_count": 0 },
            }),
        );
        let frame = update(json!({ "msg": words("hi"), "key": seat()["session"] }));
        records.reached(&frame, 3, 1);
        assert_eq!(held(&records)["header"]["seq"], json!(5), "a replay below the count holds");

        records.reached(&frame, 7, 2);
        assert_eq!(
            held(&records)["header"]["seq"],
            json!(9),
            "and one above it advances by its span"
        );
    }

    /// **An MCP refresh that failed is drawn beside the servers the last
    /// good read gave**, and the next read landing is the staleness ending.
    #[test]
    fn an_mcp_operation_error_lands_and_a_read_clears_it() {
        let mut records = open();
        assert!(records.apply(&seated(
            "mcp_operation_error",
            json!({
                "error": { "server_name": "srv", "operation": "status", "message": "timed out" },
            }),
        ))
        .is_empty());
        assert_eq!(
            held(&records)["mcp_operation_error"],
            json!({ "server_name": "srv", "operation": "status", "message": "timed out" }),
            "the failure is on the record",
        );

        records.apply(&seated("mcp_snapshot", json!({ "servers": [] })));
        assert_eq!(
            held(&records)["mcp_operation_error"],
            Value::Null,
            "the read that landed ended the failure",
        );
    }

    /// **The seat's terminal replaces the record's own field**, whatever the
    /// frame says it is now, closed included.
    #[test]
    fn a_terminal_frame_replaces_the_records_terminal() {
        let mut records = open();
        let opened =
            seated("terminal_changed", json!({ "terminal": { "id": 4, "state": "open" } }));
        records.apply(&opened);
        assert_eq!(held(&records)["terminal"], json!({ "id": 4, "state": "open" }));

        records.apply(&seated("terminal_changed", json!({ "terminal": null })));
        assert_eq!(held(&records)["terminal"], Value::Null, "a close clears the field");
    }

    /// **A terminal hand-off parks and clears by its own id**, through the
    /// key the page keys it on.
    #[test]
    fn a_terminal_hand_off_parks_and_clears() {
        let mut records = open();
        records.apply(&seated(
            "terminal_hand_off_pending",
            json!({ "handoff": { "id": "t1", "command": "htop" } }),
        ));
        assert_eq!(
            held(&records)["pending_asks"],
            json!([{ "kind": "terminal_hand_off", "request": { "id": "t1", "command": "htop" } }]),
            "the ask is parked",
        );

        records.apply(&seated("terminal_hand_off_resolved", json!({ "id": "t1" })));
        assert_eq!(held(&records)["pending_asks"], json!([]), "and its own id clears it");
    }

    /// **A document hand-off's draft is the whole payload**, and it clears
    /// on `doc:<id>` as the page's own fold keys it.
    #[test]
    fn a_document_hand_off_parks_and_clears() {
        let mut records = open();
        records.apply(&seated(
            "document_hand_off_pending",
            json!({ "id": "d1", "path": "/tmp/spec.md", "reviewable": true }),
        ));
        assert_eq!(
            held(&records)["pending_asks"],
            json!([{
                "kind": "document_hand_off",
                "request": {
                    "id": "d1",
                    "path": "/tmp/spec.md",
                    "reviewable": true,
                    // The draft is the whole frame payload, `key` included,
                    // exactly as the page's own fold parks it.
                    "key": seat()["session"],
                },
            }]),
            "the draft is parked whole",
        );

        records.apply(&seated("document_hand_off_resolved", json!({ "id": "d1" })));
        assert_eq!(held(&records)["pending_asks"], json!([]), "and its own id clears it");
    }

    /// **The record-rebuilt set covers the record-rebuildable fold arms.**
    /// This is a hand-kept list kept in lockstep with `seat_update`'s match
    /// arms except the page-only exclusion: a parked `seat_frames` answer
    /// withholds exactly the updates `seat_update` rebuilds, save the one
    /// arm whose page effect the record does not rebuild; every other
    /// variant still reaches the page through the ring.
    #[test]
    fn rebuilt_by_record_covers_the_record_rebuildable_fold_arms() {
        for variant in [
            "connection_failed",
            "chat_appended",
            "hook_observation",
            "context_usage_snapshot",
            "mcp_snapshot",
            "work_changed",
            "monitors_changed",
            "background_tasks_changed",
            "processes_changed",
            "slash_commands_changed",
            "subagents_changed",
            "subagent_cards_changed",
            "file_index_changed",
            "permission_request",
            "question_request",
            "slack_post_pending",
            "browser_hand_off_pending",
            "terminal_hand_off_pending",
            "document_hand_off_pending",
            "terminal_changed",
            "settings_write_pending",
            "vault_ask_pending",
            "prompt_queued",
            "prompt_lifecycle",
            "prompt_cancel_resolved",
            "pending_interaction_resolved",
            "slack_draft_resolved",
            "browser_hand_off_resolved",
            "terminal_hand_off_resolved",
            "document_hand_off_resolved",
            "settings_write_resolved",
            "vault_ask_resolved",
            "turn_complete",
            "turn_cancelled",
            "turn_error",
            "machine_turn",
        ] {
            let update = seated(variant, json!({}));
            assert!(rebuilt_by_record(&update), "{variant} is folded by seat_update");
        }
        for variant in [
            "notice",
            "review_activity_notice",
            "set_mode_failed",
            "set_model_failed",
            "tasks_changed",
            "task_detail",
            "cron_schedules_changed",
            "connector_subscriptions_changed",
            "peer_envelope_appended",
            "gotify_notification_appended",
            "slack_message_appended",
            "voice_mode_state",
            "releasing",
            "dictate_started",
            "dictate_ended",
            "voice_audio",
            "spawning",
            "connected",
            "session_replaced",
            "something_new",
        ] {
            let update = seated(variant, json!({}));
            assert!(!rebuilt_by_record(&update), "{variant} is not folded by seat_update");
        }
        let update = seated("mcp_operation_error", json!({}));
        assert!(
            !rebuilt_by_record(&update),
            "mcp_operation_error folds the record, but its page effect is not rebuilt by a snapshot",
        );
        assert!(!rebuilt_by_record(&json!(null)), "a non-update folds nothing");
    }
}
