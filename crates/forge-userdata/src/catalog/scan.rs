//! Offline session scanners - stateless filesystem helpers that read
//! transcripts from `<config_dir>/projects/<project_key>/*.jsonl`.
//!
//! - [`list_sessions`] - lists sessions, either for one project or all.
//! - [`get_session_messages`] - reads the full transcript for one session.
//!
//! Session metadata ([`list_sessions`]) comes from an internal head +
//! tail lite read, so the fields it parses cost two 64 KiB reads
//! whatever the transcript's size. The thread tag is the exception and
//! is read in full: it can sit anywhere in the file and the last one
//! wins, so there is no window that settles it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use forge_primitives::{
    FORGE_THREAD_TAG_PREFIX, SDKSessionInfo, SessionHistory, SessionMessage, SessionMessageKind,
    thread_tag,
};
use forge_sdk::projects_dir_for;

/// True if `s` is a canonical 8-4-4-4-12 hyphenated UUID. The length
/// guard rejects the hyphenless / braced / URN forms that
/// `Uuid::try_parse` otherwise accepts - session ids on disk are always
/// the hyphenated form the CLI emits.
pub(crate) fn is_valid_uuid(s: &str) -> bool {
    s.len() == 36 && Uuid::try_parse(s).is_ok()
}

const MAX_SANITIZED_LENGTH: usize = 200;

/// Open `dir` for directory iteration. NotFound is the expected case
/// for the catalog's projects/ tree on a fresh forge install and is
/// silent; real I/O failures (perm denied, broken FS) log at warn
/// so the user gets a triage signal rather than silently empty
/// catalog reads.
fn try_read_dir(dir: &Path) -> Option<fs::ReadDir> {
    match fs::read_dir(dir) {
        Ok(iter) => Some(iter),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!(
                target: "forge_agent::userdata::catalog",
                path = %dir.display(),
                error = %e,
                "failed to read catalog directory"
            );
            None
        }
    }
}

/// Size of the head / tail byte buffer for lite metadata reads.
/// The CLI constant - match exactly so
/// the two implementations slice transcripts at the same boundary.
const LITE_READ_BUF_SIZE: u64 = 65_536;

/// Crate-internal re-export of the path sanitiser - other modules need
/// it to derive the same on-disk project-key layout the CLI uses. Not
/// part of the public API; downstream consumers should call
/// [`project_key_for_directory`] instead.
pub(crate) fn sanitize_path_public(name: &str) -> String {
    sanitize_path(name)
}

/// Map a directory path to the CLI's on-disk project key. Canonicalises
/// the path first and then applies the CLI's JS-style sanitisation
/// hash. `None` defaults to `"."` (the process's current working
/// directory).
pub fn project_key_for_directory(path: Option<&str>) -> String {
    sanitize_path(&canonicalize_path(path.unwrap_or(".")))
}

/// Resolve a directory to its realpath and apply NFC normalisation.
/// Wraps the CLI's `_canonicalize_path` (falls back to the input,
/// NFC-normalised, when the path can't be canonicalised: most
/// commonly because it doesn't exist). NFC is essential on
/// filesystems that don't auto-normalise (Linux ext4, Windows NTFS)
/// so decomposed inputs still hash to the CLI's on-disk
/// project-key layout.
fn canonicalize_path(path: &str) -> String {
    let resolved = match fs::canonicalize(path) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(_) => path.to_string(),
    };
    resolved.nfc().collect()
}

/// Whether this read has already kept a row under `uuid`.
///
/// **The key a re-appended block is deduped by.** A transcript can carry a
/// block of records twice: the copies share `uuid`, `type` and the message
/// content, and may differ in metadata fields (`slug`, `promptId`, a zeroed
/// `usage`). `uuid` is what names the pair, and a row with no `uuid` names
/// nothing to dedupe on and is never a repeat.
fn already_kept(seen: &mut std::collections::HashSet<String>, uuid: &str) -> bool {
    !uuid.is_empty() && !seen.insert(uuid.to_owned())
}

fn parse_session_messages<R: std::io::Read>(reader: R) -> SessionHistory {
    let mut out = Vec::new();
    let mut compaction_count = 0_u32;
    let mut seen = std::collections::HashSet::new();
    // Queued prompts held until the row that says the CLI took one. The
    // attachment names the press; the remove row names the start, and that is
    // where the live path drew the words.
    let mut queued = Vec::new();
    for (idx, line_res) in BufReader::new(reader).lines().enumerate() {
        let line = match line_res {
            Ok(l) => l,
            Err(e) => {
                // The compaction count is also truncated here, and it is
                // rendered hidden at zero, so without naming it a torn
                // read is indistinguishable from a session that never
                // compacted. The transcript dir is file-sync replicated,
                // so a torn read is a live case.
                tracing::warn!(
                    line_no = idx,
                    error = %e,
                    compactions_counted_before_truncation = compaction_count,
                    "session scan: read failed; truncating both the message list and the compaction count"
                );
                break;
            }
        };
        if line.is_empty() {
            continue;
        }
        let value = match serde_json::from_str::<Value>(&line) {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!(
                    line_no = idx,
                    error = %e,
                    "session scan: skipping unparseable line"
                );
                continue;
            }
        };
        if let Some(remove) = queue_remove_row(&value) {
            let row = queued_start_row(&mut queued, &value, remove);
            if !already_kept(&mut seen, &row.uuid) {
                out.push(row);
            }
            continue;
        }
        let Some((message, boundary)) = transcript_row(&value) else {
            continue;
        };
        if is_queued_attachment_row(&value) {
            queued.push(message);
            continue;
        }
        if already_kept(&mut seen, &message.uuid) {
            continue;
        }
        if boundary {
            compaction_count = compaction_count.saturating_add(1);
        }
        out.push(message);
    }
    // A prompt with no remove row never started: the live path drew no row
    // for it, and neither does the read.
    SessionHistory { messages: out, compaction_count }
}

/// Whether a transcript line is the attachment the CLI writes for a prompt
/// queued mid-turn.
///
/// **The harness's own completion notices are not these.** A background
/// task's notice is pressed into the turn that was already running - it was
/// never waiting in the queue - so its attachment row is its row, where the
/// run ended. Only a prompt the CLI took moves to its remove row, at the
/// turn's end or absorbed into the running turn.
fn is_queued_attachment_row(value: &Value) -> bool {
    if value.get("type").and_then(Value::as_str) != Some("attachment") {
        return false;
    }
    let Some(attachment) = value.get("attachment") else { return false };
    attachment.get("type").and_then(Value::as_str) == Some("queued_command")
        && attachment.get("commandMode").and_then(Value::as_str) != Some("task-notification")
}

/// The removal reasons that mean the CLI TOOK the prompt, read off this
/// machine's transcripts: `absorbed_mid_turn` (pressed into the running
/// turn), `delivered_to_agent` (handed over at its boundary), and the empty
/// reason on rows written before the field existed. Any other reason did not
/// start the prompt and draws no row.
const START_REASONS: [&str; 3] = ["absorbed_mid_turn", "delivered_to_agent", ""];

/// The `queue-operation remove` line as the queued prompt's row, or `None`
/// for any other line.
///
/// **The remove is the start.** The CLI writes it when it takes the prompt
/// out of its queue - at the end of the turn that was running, or absorbed
/// into it - so the row's clock is that removal, not the press. Only a
/// reason in [`START_REASONS`] takes the prompt.
fn queue_remove_row(value: &Value) -> Option<SessionMessage> {
    if value.get("type").and_then(Value::as_str) != Some("queue-operation")
        || value.get("operation").and_then(Value::as_str) != Some("remove")
    {
        return None;
    }
    let reason = value.get("reason").and_then(Value::as_str).unwrap_or_default();
    if !START_REASONS.contains(&reason) {
        return None;
    }
    let content = value.get("content").and_then(Value::as_str)?;
    // A background task's notice was absorbed into the running turn, so its
    // attachment already drew the row where the task ended; the removal is
    // not a prompt start and draws nothing.
    if content.trim_start().starts_with("<task-notification>") {
        return None;
    }
    let attachment = serde_json::json!({ "prompt": content });
    Some(SessionMessage {
        kind: SessionMessageKind::User,
        uuid: queue_row_id(value),
        session_id: value.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_owned(),
        message: synthesize_queued_command_message(&attachment),
        parent_tool_use_id: None,
        timestamp: value.get("timestamp").and_then(Value::as_str).map(str::to_owned),
        tool_use_result: None,
        synthetic: false,
    })
}

/// The row's id, minted from the one line an anchored read can reproduce.
fn queue_row_id(value: &Value) -> String {
    use std::hash::{Hash as _, Hasher as _};
    let timestamp = value.get("timestamp").and_then(Value::as_str).unwrap_or_default();
    let content = value.get("content").and_then(Value::as_str).unwrap_or_default();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    content.hash(&mut hasher);
    format!("queue-remove-{timestamp}-{:x}", hasher.finish())
}

/// The prompt words an attachment row's synthesised message carries.
fn queued_prompt_text(row: &SessionMessage) -> Option<&str> {
    row.message.get("content").and_then(Value::as_array)?.iter().find_map(|block| {
        (block.get("type")?.as_str()? == "queued_command")
            .then(|| block.get("prompt")?.as_str())
            .flatten()
    })
}

/// The row a remove line draws, taking the attachment that named the press if
/// one is waiting.
///
/// The attachment is what carries a multi-modal prompt's blocks, its
/// `commandMode` and the `source_uuid` the live row pairs with; the remove
/// line contributes the position, the clock and the id.
fn queued_start_row(
    queued: &mut Vec<SessionMessage>,
    remove: &Value,
    mut row: SessionMessage,
) -> SessionMessage {
    let content = remove.get("content").and_then(Value::as_str).unwrap_or_default();
    // **Exact words only.** A single pending attachment is not a safe guess:
    // two prompts can be in play, and pairing by position would draw one
    // prompt's words under another prompt's start.
    let at = queued.iter().position(|held| queued_prompt_text(held) == Some(content));
    if let Some(at) = at {
        let attachment = queued.remove(at);
        row.message = attachment.message;
        row.parent_tool_use_id = attachment.parent_tool_use_id;
        row.synthetic = attachment.synthetic;
        if row.session_id.is_empty() {
            row.session_id = attachment.session_id;
        }
    }
    row
}

/// Whether a transcript row carries this frame.
///
/// **The row rule's other half, and the one place it is stated.** A frame
/// whose kind no row round-trips - a `Result`, a thinking-token frame, a
/// `system` subtype whose row belongs to another surface - is one the live
/// stream emits and the CLI never writes, so a copy holding it counts a frame
/// the file counts no row for. That difference is what a page below the floor
/// has to be numbered through, by whoever still holds the frames the drops
/// took.
///
/// **A live hook frame has no row, though the read now serves hook rows.** The
/// CLI mints three ids for one run - the attachment row's uuid, the live
/// `hook_id` and the live frame's uuid - and none of them equals another, so a
/// live hook frame names no row a walk could resolve; the row the read
/// synthesizes is a copy of the run, not the frame. The answer stays false,
/// which is what keeps a stop off a frame the file cannot be asked for.
pub fn has_a_transcript_row(message: &forge_primitives::Message) -> bool {
    use forge_primitives::Message;
    // The row rule drops a sub-agent's frame, so a frame naming one has no
    // row either, whatever its kind: a numbering that counted it as having
    // one would be off for every page below it.
    let parent = match message {
        Message::User { parent_tool_use_id, .. }
        | Message::Assistant { parent_tool_use_id, .. }
        | Message::StopHookSummary { parent_tool_use_id, .. } => parent_tool_use_id.as_deref(),
        // The session task stamps a sub-agent's refusal with the dispatch it
        // belongs under, and the row rule drops it like any parented frame.
        Message::PermissionDenied { extras, .. } => {
            extras.get("parent_tool_use_id").and_then(Value::as_str)
        }
        _ => None,
    };
    if forge_primitives::names_a_dispatch(parent) {
        return false;
    }
    match message {
        Message::User { .. }
        | Message::Assistant { .. }
        | Message::StopHookSummary { .. }
        | Message::CompactBoundary { .. }
        | Message::PermissionDenied { .. }
        | Message::Notification { .. }
        // Typed system subtypes whose rows the read keeps: the conversation
        // draws a turn duration, and a dispatch's progress is read off the
        // row the scan keeps, so the numbering must count it.
        | Message::TurnDuration { .. }
        | Message::TaskProgress { .. } => true,
        // A generic `system` row has a row unless its subtype is one whose
        // row is drawn elsewhere: the read keeps the set the client draws.
        Message::System { subtype, .. } => {
            !SYSTEM_ROWS_DRAWN_ELSEWHERE.contains(&subtype.as_str())
        }
        // An unknown top-level frame has a row unless its type is one of the
        // transcript's own bookkeeping kinds, which no live stream emits.
        Message::Unknown { type_str, .. } => !UNSERVED_ROWS.contains(&type_str.as_str()),
        _ => false,
    }
}

/// The `system` subtypes whose row is not the conversation's: the task
/// lifecycle lands on its call's row, the background-task and command lists
/// feed their own surfaces, the handshake is not content, and a hook run
/// draws from its attachment row.
///
/// **The client filters the same list** (its own `SYSTEM_DRAWN_ELSEWHERE`),
/// because the read and the live path are one obligation - with one split
/// the carriers force: `task_notification` is here because a transcript never
/// holds the frame (the CLI persists the same event as a user notice row),
/// while the client draws the frame live, since there it is the completion's
/// only carrier. The test below names that entry and holds the rest in step.
const SYSTEM_ROWS_DRAWN_ELSEWHERE: [&str; 11] = [
    "task_started",
    "task_updated",
    "task_notification",
    "background_tasks_changed",
    "commands_changed",
    "init",
    "status",
    "thinking_tokens",
    "hook_started",
    "hook_progress",
    "hook_response",
];

/// Top-level rows the read does not serve, of two kinds: the transcript's
/// own bookkeeping, which the CLI writes to disk and never streams, and the
/// wire types that live only on the stream and have no durable row.
///
/// **A row not named here is an unknown type, and draws as itself.** These
/// are the types the read has always dropped, so keeping one would change
/// what a reopened conversation holds rather than restore what a live one
/// drew.
const UNSERVED_ROWS: [&str; 18] = [
    // Bookkeeping the CLI writes and never streams.
    "last-prompt",
    "atis-latch",
    "queue-operation",
    "worktree-state",
    "mode",
    "pr-link",
    "tag",
    "permission-mode",
    "cost-state",
    "ai-title",
    "file-history-snapshot",
    "summary",
    // Wire-only kinds: a row of one of these is a fixture's or an artefact's,
    // not something the CLI persists.
    "result",
    "error",
    "rate_limit_event",
    "command_lifecycle",
    "stream_event",
    "tool_progress",
];

/// One transcript row as the session's message, or `None` for a row that is
/// not one. The flag says the row is a compaction boundary, which the read
/// counts.
///
/// **The one row rule, shared by every read of a transcript.** A resume walks
/// the whole file and the paging span read walks a window of it, and a second
/// copy of this is how the two would come to type the same row differently.
fn transcript_row(value: &Value) -> Option<(SessionMessage, bool)> {
    let row_type = value.get("type").and_then(Value::as_str);
    let mut boundary = false;
    let (kind, message) = match row_type {
        Some("user") => (SessionMessageKind::User, value.get("message").cloned()),
        Some("assistant") => (SessionMessageKind::Assistant, value.get("message").cloned()),
        // Attachment rows hold claude's persisted record of mid-turn
        // queued inputs - `{"type":"attachment", "attachment":{"type":
        // "queued_command", "prompt":"...", "commandMode":"prompt"}}`.
        // On replay we hoist them into a synthetic user envelope
        // whose single content block is the `queued_command`, so the
        // downstream walker reconstructs the user bubble that was
        // never on the wire as a regular user message.
        Some("attachment") => match value.get("attachment") {
            Some(att) if att.get("type").and_then(Value::as_str) == Some("queued_command") => {
                (SessionMessageKind::User, Some(synthesize_queued_command_message(att)))
            }
            // **A hook's own record is the row its live frames drew.** The
            // live stream sends a run as `system/hook_*` frames and the
            // transcript persists it as an attachment; dropping the row left a
            // page without rows the live conversation drew (rule 25), and
            // every later landing reconciled against a copy that had none of
            // them.
            //
            // **The served set is the live wire's**: the SessionStart and
            // Setup runs it gates live hook frames on, in their success,
            // cancelled and non-blocking-error records. Every other event's
            // rows stay the CLI's own context, and `hook_additional_context`
            // is not a run at all - the live path drew none of them as a row,
            // so a read that did would show a reader rows they never had.
            Some(att) if is_hook_attachment(att) => {
                (SessionMessageKind::System, Some(synthesize_hook_frame(value, att)))
            }
            _ => return None,
        },
        // The only durable record of how often this session has compacted
        // and of where each cut fell - nothing else survives a resume.
        // Counted by the caller, and the row is kept so a resumed conversation
        // draws its boundaries the way a live one does.
        Some("system")
            if value.get("subtype").and_then(Value::as_str) == Some("compact_boundary") =>
        {
            boundary = true;
            // Keyed on what the row yielded rather than on the metadata
            // object being there: the plausible drift is a rename inside it
            // (`preTokens`, per the primitives test), which leaves the
            // object present and one field unread - a row drawn without
            // that fact, and nothing else saying why. The live arm warns on
            // the same degradation. Every modelled field is read here, so a
            // rename of any one of them lands in this record.
            let missing = missing_boundary_facts(value);
            if !missing.is_empty() {
                let uuid = value.get("uuid").and_then(Value::as_str).unwrap_or_default();
                let session = session_in_row(value);
                tracing::warn!(
                    target: "forge_agent::userdata::catalog",
                    event_name = "compact_boundary_missing_facts",
                    uuid,
                    session,
                    missing = %missing.join(", "),
                    "compact_boundary row did not yield every fact; counted, but the kept frame arrives untyped",
                );
            }
            (SessionMessageKind::System, Some(compact_boundary_frame(value)))
        }
        // What the turn's hooks did. A system row is the frame the wire
        // sends, so it is kept whole; the one field the frame's decoder
        // spells differently is the session.
        Some("system")
            if value.get("subtype").and_then(Value::as_str) == Some("stop_hook_summary") =>
        {
            (SessionMessageKind::System, Some(wire_session_frame(value)))
        }
        // **The system rows the live conversation draws.** A refusal, a
        // failed API call, an informational line, a notification and any
        // other subtype whose row is the conversation's are each a line the
        // session was told and the CLI persists, and the scan dropped every
        // system row but the two above - so a resumed seat or a reopened page
        // lost frames the live view had (rule 25). Kept whole, in the shape
        // the wire sends, with the wire's own spelling of the session stamped
        // on. A row whose subtype draws elsewhere keeps dropping here, the
        // same list the client filters.
        Some("system")
            if value
                .get("subtype")
                .and_then(Value::as_str)
                .is_none_or(|subtype| !SYSTEM_ROWS_DRAWN_ELSEWHERE.contains(&subtype)) =>
        {
            (SessionMessageKind::System, Some(wire_session_frame(value)))
        }
        // **A top-level row this build has no kind for draws as itself.** The
        // row is kept whole and decoded by the same decoder the wire feeds -
        // `messages_from_rows` presents it under the `system` arm, the one
        // that hands a frame straight to `Message`. The rows the read has
        // never served stay out (see [`UNSERVED_ROWS`]).
        Some(other) if other != "system" && !UNSERVED_ROWS.contains(&other) => {
            (SessionMessageKind::System, Some(value.clone()))
        }
        _ => return None,
    };
    // The same rule the fold reads a frame by: a parent id that names a
    // dispatch, which on the wire is never empty and never null.
    if value
        .get("parent_tool_use_id")
        .and_then(Value::as_str)
        .is_some_and(|parent| !parent.trim().is_empty())
    {
        return None;
    }
    let uuid = value.get("uuid").and_then(Value::as_str).unwrap_or_default().to_string();
    let sess = session_in_row(value);
    let timestamp = value.get("timestamp").and_then(Value::as_str).map(str::to_owned);
    // The CLI's own stamps that nobody typed this row. They do not
    // co-occur - the reminder carries `isMeta` and `turnCompanion`, a
    // compaction summary carries `isCompactSummary` and
    // `isVisibleInTranscriptOnly` and no `isMeta` - and the wire writes
    // the whole set as one `isSynthetic`, so reading a subset here is
    // what let a summary be the reader's turn on resume and the harness's
    // line live.
    let synthetic = ["isMeta", "isCompactSummary", "isVisibleInTranscriptOnly", "turnCompanion"]
        .iter()
        .any(|flag| value.get(flag).and_then(Value::as_bool).unwrap_or(false));
    Some((
        SessionMessage {
            kind,
            uuid,
            session_id: sess,
            message: message.unwrap_or(Value::Null),
            parent_tool_use_id: None,
            timestamp,
            tool_use_result: value.get("toolUseResult").filter(|result| !result.is_null()).cloned(),
            synthetic,
        },
        boundary,
    ))
}

/// The session a transcript row belongs to. The wire spells it
/// `session_id`; a row the CLI wrote spells it `sessionId`.
fn session_in_row(value: &Value) -> String {
    value
        .get("session_id")
        .or_else(|| value.get("sessionId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// A kept row carrying the session under the spelling the live frame sends.
///
/// **The CLI writes `sessionId` and the wire sends `session_id`.** Stamping
/// the wire's spelling onto a clone that still held the CLI's put both in the
/// frame, so the raw a reader opens showed the session twice (the maintainer, 2026-10-28).
fn wire_session_frame(value: &Value) -> Value {
    let mut frame = value.clone();
    if let Some(record) = frame.as_object_mut() {
        record.remove("sessionId");
        record.insert("session_id".into(), Value::String(session_in_row(value)));
    }
    frame
}

/// Which of the facts the kept boundary frame reads the row did not yield -
/// the trigger, and the counts either side of the cut.
///
/// Read off the same three fields `compact_boundary_frame` builds from, and
/// named rather than counted because the record built from this is the only
/// thing that would say which disk key moved.
fn missing_boundary_facts(value: &Value) -> Vec<&'static str> {
    let metadata = value.get("compactMetadata");
    let read = |key: &str| metadata.and_then(|metadata| metadata.get(key));
    [
        ("trigger", read("trigger").and_then(Value::as_str).is_none()),
        ("preTokens", read("preTokens").and_then(Value::as_u64).is_none()),
        ("postTokens", read("postTokens").and_then(Value::as_u64).is_none()),
    ]
    .into_iter()
    .filter_map(|(fact, absent)| absent.then_some(fact))
    .collect()
}

/// The boundary row in the shape the wire sends.
///
/// A transcript spells its metadata flat and camelCase (`compactMetadata`,
/// `preTokens`), while the decoder keys on the wire's nesting - so a row handed
/// on as read decodes as a generic system frame, and draws bare or half-filled
/// where a live boundary draws its counts. The row's own stamp rides with it:
/// the frame is built here rather than copied, so this is where a page's clock
/// would lose the one fact only the file has.
fn compact_boundary_frame(value: &Value) -> Value {
    let metadata = value.get("compactMetadata");
    let field =
        |key: &str| metadata.and_then(|metadata| metadata.get(key)).cloned().unwrap_or(Value::Null);
    let mut frame = serde_json::json!({
        "type": "system",
        "subtype": "compact_boundary",
        "session_id": session_in_row(value),
        "uuid": value.get("uuid").and_then(Value::as_str).unwrap_or_default(),
        "compact_metadata": {
            "trigger": field("trigger"),
            "pre_tokens": field("preTokens"),
            "post_tokens": field("postTokens"),
        },
    });
    if let Some(timestamp) = value.get("timestamp") {
        frame["timestamp"] = timestamp.clone();
    }
    frame
}

/// Build a `{"role":"user","content":[{queued_command}]}` envelope from
/// a JSONL attachment row's `attachment` field. Used during session
/// replay to surface mid-turn queued inputs that claude persisted as
/// `type:"attachment"` rows (which the scanner would otherwise skip).
fn synthesize_queued_command_message(attachment: &Value) -> Value {
    let mut block = serde_json::Map::new();
    block.insert("type".into(), Value::String("queued_command".into()));
    if let Some(prompt) = attachment.get("prompt") {
        block.insert("prompt".into(), prompt.clone());
    }
    if let Some(mode) = attachment.get("commandMode") {
        block.insert("commandMode".into(), mode.clone());
    }
    if let Some(src) = attachment.get("source_uuid") {
        block.insert("source_uuid".into(), src.clone());
    }
    serde_json::json!({
        "role": "user",
        "content": [Value::Object(block)],
    })
}

/// The hook events whose runs the live stream forwards, and therefore the only
/// ones a read serves as rows.
///
/// **The CLI gates live hook frames on these outside remote.** A page that
/// drew any other event would show rows the live view never had - a divergence
/// the read would introduce rather than repair - so the rest of the file's
/// hook rows stay context the CLI keeps for itself.
fn live_hook_event(attachment: &Value) -> bool {
    matches!(attachment.get("hookEvent").and_then(Value::as_str), Some("SessionStart" | "Setup"))
}

/// Whether an attachment row records a hook run the live stream forwards.
///
/// The persisted run records are the success, the cancelled run and the
/// non-blocking error; `hook_additional_context` is aggregate context rather
/// than a run, and the live path drew it as none.
fn is_hook_attachment(attachment: &Value) -> bool {
    live_hook_event(attachment)
        && matches!(
            attachment.get("type").and_then(Value::as_str),
            Some("hook_success" | "hook_cancelled" | "hook_non_blocking_error")
        )
}

/// One persisted hook run as the live frame the chat folds.
///
/// **The two carriers' ids never meet.** The CLI stamps the row a uuid of its
/// own, the live run a `hook_id` and the live frame another uuid - three
/// distinct ids for one run - so a read copy that borrowed any of them would
/// still name nothing the held frame names. The row keeps its own uuid, and
/// `transcript` marks it as the read's copy: the client pairs it with a held
/// live run of the same event and name, and keeps one row.
fn synthesize_hook_frame(row: &Value, attachment: &Value) -> Value {
    let mut frame = serde_json::Map::new();
    frame.insert("type".into(), Value::String("system".into()));
    frame.insert("subtype".into(), Value::String("hook_response".into()));
    if let Some(id) = row.get("uuid") {
        frame.insert("hook_id".into(), id.clone());
        frame.insert("uuid".into(), id.clone());
    }
    for (field, from) in [("hook_name", "hookName"), ("hook_event", "hookEvent")] {
        if let Some(held) = attachment.get(from) {
            frame.insert(field.into(), held.clone());
        }
    }
    // **The live frame's own fields, all of them.** `HookResponse` in the
    // primitives requires every one, and a cancelled row carries none of the
    // stream fields at all: a frame that omitted them would decode as the
    // generic system shape rather than the typed response the live wire sends.
    // Absent ones are the empty value the live frame's own type carries.
    frame.insert("output".into(), Value::String(hook_output(attachment).unwrap_or_default()));
    for field in ["stdout", "stderr"] {
        let held = attachment.get(field).and_then(Value::as_str).unwrap_or_default();
        frame.insert(field.into(), Value::String(held.to_owned()));
    }
    let code = attachment.get("exitCode").and_then(Value::as_i64).unwrap_or(0);
    frame.insert("exit_code".into(), Value::Number(code.into()));
    frame.insert("outcome".into(), hook_outcome(attachment));
    frame.insert("session_id".into(), Value::String(session_in_row(row)));
    frame.insert("transcript".into(), Value::Bool(true));
    Value::Object(frame)
}

/// The outcome the live frame reports for one persisted run record.
///
/// A timeout is persisted as a cancellation with `timedOut`, and draws as a
/// cancelled run; a non-blocking error is the error outcome the live path
/// sends for it.
fn hook_outcome(attachment: &Value) -> Value {
    let outcome = match attachment.get("type").and_then(Value::as_str) {
        Some("hook_non_blocking_error") => "error",
        Some("hook_cancelled") => "cancelled",
        _ => "success",
    };
    Value::String(outcome.to_owned())
}

/// What one persisted hook run printed, as a `hook_response` frame carries it.
///
/// `content` is the combined output, a string or the lines of one; the raw
/// streams are the fallback, `stdout` first, so a row whose combined field is
/// empty still draws what the hook wrote. Both branches read the same way: a
/// value that is only whitespace is nothing to draw.
fn hook_output(attachment: &Value) -> Option<String> {
    let held = match attachment.get("content") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Array(lines)) => {
            Some(lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"))
        }
        _ => None,
    };
    held.into_iter()
        .chain(
            ["stdout", "stderr"].iter().filter_map(|field| {
                attachment.get(field).and_then(Value::as_str).map(str::to_owned)
            }),
        )
        .find(|text| !text.trim().is_empty())
}

/// Sanitise a path the same way the `claude` CLI does -
/// non-alphanumerics become hyphens, and overlong paths are
/// truncated with a base-36 hash suffix (matching JS's
/// `String.prototype.hashCode` trick).
fn sanitize_path(name: &str) -> String {
    let sanitized: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    if sanitized.len() <= MAX_SANITIZED_LENGTH {
        return sanitized;
    }
    let hash = simple_hash(name);
    let truncated: String = sanitized.chars().take(MAX_SANITIZED_LENGTH).collect();
    format!("{truncated}-{hash}")
}

/// 32-bit integer hash to base-36, matching the CLI's directory naming.
fn simple_hash(s: &str) -> String {
    let mut h: i64 = 0;
    for ch in s.chars() {
        let c = ch as i64;
        h = (h << 5).wrapping_sub(h).wrapping_add(c);
        // Emulate JS `hash |= 0` (coerce to 32-bit signed int)
        h &= 0xFFFF_FFFF;
        if h >= 0x8000_0000 {
            h -= 0x1_0000_0000;
        }
    }
    let mut n = h.unsigned_abs();
    if n == 0 {
        return "0".into();
    }
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    while n > 0 {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn project_dir_for(config_dir: &Path, project_path: &str) -> PathBuf {
    projects_dir_for(config_dir).join(sanitize_path(&canonicalize_path(project_path)))
}

/// Bounded-concurrency cap for [`list_sessions`] per-file lite reads.
///
/// Each transcript costs an open, a head read, a tail seek, and a tail
/// read, plus UTF-8 validation. On a project-rich install (~50 projects,
/// ~10 sessions each) the serial walk dominates connect time; capping
/// at 16 keeps fd pressure low while still saturating an SSD.
const LIST_SESSIONS_MAX_CONCURRENT: usize = 16;

/// True when `info` represents a forge seat session: one whose transcript
/// carries a `forge:thread:<label>` tag. The pre-cut `forge:worker:` prefix
/// is still a seat tag and is read as one - historical transcripts must not
/// reappear as a project seat's own sessions.
pub fn should_exclude_thread_tag(info: &SDKSessionInfo) -> bool {
    info.tag
        .as_deref()
        .is_some_and(|t| t.starts_with(FORGE_THREAD_TAG_PREFIX) || t.starts_with("forge:worker:"))
}

/// Which thread sessions a listing may carry.
///
/// The seat decides, not the directory: a non-git thread runs in the
/// project root, so its own sessions sit in the same directory as its
/// orchestrator's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Threads {
    /// None. An orchestrator's listing is the project's own sessions and never
    /// its threads', and the boot catalog wants the same.
    Hidden,
    /// Only the transcripts tagged for `label`: what a thread ran under
    /// its own label is what it can resume.
    Only(String),
}

/// List sessions. When `directory` is `Some`, scans that project dir;
/// when `None`, scans every project directory under `config_dir`'s
/// `projects/` tree. A capped listing stats each candidate for its mtime,
/// reads newest first on the tokio blocking pool (at most 16 at once), and
/// stops once the rows the cap serves are in hand - a short batch is filled
/// by the next, so the cap bounds the reads without shortening the listing.
/// An uncapped listing (the boot scan) reads every candidate. `threads`
/// decides which thread-tagged rows may appear, and it lands before the
/// cap: a listing is never shortened by rows it would not have carried.
///
/// # Panics
///
/// Never - filesystem errors fall through and produce an empty Vec.
///
/// `tag_cache` carries the previous run's tag scans so an unchanged
/// transcript is not re-read end to end. `None` reads every byte of
/// every file, which is what a caller with no store must do. A thread's
/// listing also skips the READ of a transcript that cache tags for another
/// seat: its tag cannot match, and the head-and-tail read is the cost a
/// non-git thread on a large project paid on every seat open (#2567).
pub async fn list_sessions(
    config_dir: &Path,
    directory: Option<&str>,
    limit: Option<usize>,
    offset: usize,
    threads: Threads,
    tag_cache: Option<&std::sync::Arc<SessionTagCache>>,
) -> Vec<SDKSessionInfo> {
    let search_dirs: Vec<PathBuf> = if let Some(dir) = directory {
        vec![project_dir_for(config_dir, dir)]
    } else {
        try_read_dir(&projects_dir_for(config_dir))
            .map(|iter| {
                iter.flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.path())
                    .collect()
            })
            .unwrap_or_default()
    };

    // Cheap directory walks first - collect every candidate path
    // synchronously. The expensive part is the per-file lite read,
    // which we hand off to spawn_blocking below.
    let mut candidates: Vec<PathBuf> = Vec::new();
    for project_dir in search_dirs {
        let Some(iter) = try_read_dir(&project_dir) else {
            continue;
        };
        for entry in iter.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                candidates.push(path);
            }
        }
    }

    // **A thread's listing does not read what its own tag already rules out**
    // (#2567). The head-and-tail read of every transcript in the directory is
    // the whole cost of a `/resume` list on a non-git thread, which shares
    // the project root with its orchestrator; an unchanged file the cache tags for
    // another seat (or for none) is dropped here instead. The answer is the
    // same rows either way, so the skip names itself on the log.
    if let (Threads::Only(label), Some(cache)) = (&threads, tag_cache) {
        let wanted = thread_tag(label);
        let before = candidates.len();
        // `None` is a tag this cache cannot vouch for, and that file is read.
        candidates.retain(|path| cache.carries_tag(path, &wanted).unwrap_or(true));
        if before > candidates.len() {
            // **No explicit target: the shipped directive names this module's
            // own path**, and a record under another target is filtered out
            // before it ever reaches `forge.log` (#2567).
            tracing::debug!(
                event_name = "session_scan_narrowed",
                dir = directory.unwrap_or("<every project>"),
                label = %label,
                skipped = before - candidates.len(),
                to_read = candidates.len(),
                "transcripts whose cached tag rules them out were not read",
            );
        }
    }

    // **A capped listing reads newest first and stops when it is full**
    // (#2567). Reading every candidate and cutting afterwards made a
    // long-lived thread label pay a head-and-tail read per file however few
    // rows it served; the stat here is the mtime the final order already
    // reads, so nothing is paid for an order the answer did not need.
    let mut ordered: Vec<(PathBuf, u64)> = candidates
        .into_iter()
        .map(|path| {
            let mtime = std::fs::metadata(&path)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |age| u64::try_from(age.as_millis()).unwrap_or(u64::MAX));
            (path, mtime)
        })
        .collect();
    ordered.sort_by_key(|(path, mtime)| (std::cmp::Reverse(*mtime), path.clone()));

    let wanted_tag = match &threads {
        Threads::Only(label) => Some(thread_tag(label)),
        Threads::Hidden => None,
    };
    let matches = |info: &SDKSessionInfo| match &wanted_tag {
        Some(wanted) => info.tag.as_deref() == Some(wanted.as_str()),
        None => !should_exclude_thread_tag(info),
    };
    // `None` is no cap: the boot scan reads the whole tree, which is what
    // its catalog is.
    let wanted_rows = limit.map(|l| offset.saturating_add(l));

    let mut entries: Vec<SDKSessionInfo> = Vec::new();
    let mut paths = ordered.into_iter();
    let mut set: tokio::task::JoinSet<Option<SDKSessionInfo>> = tokio::task::JoinSet::new();
    let spawn_read = |set: &mut tokio::task::JoinSet<Option<SDKSessionInfo>>, path: PathBuf| {
        let cache = tag_cache.cloned();
        set.spawn_blocking(move || read_session_info(&path, cache.as_deref()));
    };
    // **The reads stay pipelined, and the cap is counted rather than
    // re-counted.** The boot scan is uncapped and reads the whole tree, so
    // recounting the kept rows on every pass would multiply its cost by the
    // number of batches, and draining the set before refilling would leave
    // the pool idle between them.
    let mut kept = 0usize;
    loop {
        let owed = wanted_rows.map_or(usize::MAX, |wanted| wanted.saturating_sub(kept));
        if owed == 0 {
            break;
        }
        // **A batch is no wider than the rows still owed**, so a cap reads
        // the cap and not a pool's width past it. A short batch - a
        // transcript gone, or one the seat's own tag rules out - is filled by
        // the next, so the read is bounded without the listing coming up
        // short.
        let width = owed.min(LIST_SESSIONS_MAX_CONCURRENT);
        while set.len() < width {
            let Some((path, _)) = paths.next() else { break };
            spawn_read(&mut set, path);
        }
        let Some(res) = set.join_next().await else { break };
        match res {
            Ok(Some(info)) => {
                if matches(&info) {
                    kept += 1;
                }
                entries.push(info);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::debug!(
                    target: "forge_agent::catalog::scan",
                    error = %err,
                    "list_sessions: per-file read task failed",
                );
            }
        }
    }
    if let Some(wanted) = wanted_rows {
        tracing::debug!(
            event_name = "session_scan_read",
            dir = directory.unwrap_or("<every project>"),
            read = entries.len(),
            wanted,
            "the listing read the rows its cap serves, newest first",
        );
    }

    entries.sort_by_key(|e| std::cmp::Reverse(e.last_modified));
    let entries: Vec<SDKSessionInfo> = entries.into_iter().filter(|info| matches(info)).collect();
    let end = limit.map_or(entries.len(), |l| offset.saturating_add(l));
    entries.into_iter().skip(offset).take(end.saturating_sub(offset)).collect()
}

/// Tail shared by every `get_session_messages` bail. The compaction count
/// these paths return is unknown rather than zero, and the Projects-pane
/// row hides at zero, so "count says 0 on a session I know compacted"
/// has no triage path unless each bail is greppable.
const UNREAD_TRANSCRIPT_COUNT_NOTE: &str =
    "transcript unread, so the compaction count is unknown rather than zero";

/// Read the full transcript for one session.
///
/// Returns a default [`SessionHistory`] when the file can't be found or
/// opened - no messages and a **zero** compaction count, which is
/// indistinguishable from a session that never compacted. Each of those
/// paths logs `UNREAD_TRANSCRIPT_COUNT_NOTE` so the difference is
/// recoverable from the log even though it is not from the return value.
pub fn get_session_messages(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
) -> SessionHistory {
    read_session_messages(config_dir, session_id, directory, true)
}

/// [`get_session_messages`] over the session's own rows only: no sub-agent
/// sidecars are opened or folded. The handoff brief takes this one, so it
/// neither pays for the sidecar parse nor carries frames it does not read.
/// **The cold seed and page read take this one too**, so a cold seat's copy
/// is main-thread only; a resume reads the folded [`get_session_messages`]
/// so the agent cards seed and the workspace strips the parented frames from
/// the chat copy, and the repair read folds the sidecars for its numbered
/// slots.
pub fn read_session_messages_main_thread(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
) -> SessionHistory {
    read_session_messages(config_dir, session_id, directory, false)
}

fn read_session_messages(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
    fold_sidecars: bool,
) -> SessionHistory {
    if !is_valid_uuid(session_id) {
        tracing::warn!(
            %session_id,
            "get_session_messages: not a session uuid; {UNREAD_TRANSCRIPT_COUNT_NOTE}",
        );
        return SessionHistory::default();
    }
    let file_name = format!("{session_id}.jsonl");
    let candidate = if let Some(dir) = directory {
        Some(project_dir_for(config_dir, dir).join(&file_name))
    } else {
        try_read_dir(&projects_dir_for(config_dir)).and_then(|iter| {
            iter.flatten().map(|e| e.path().join(&file_name)).find(|p| p.is_file())
        })
    };
    let Some(path) = candidate else {
        tracing::debug!(
            %session_id,
            "get_session_messages: no on-disk file for session; {UNREAD_TRANSCRIPT_COUNT_NOTE}",
        );
        return SessionHistory::default();
    };
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(
                %session_id,
                path = %path.display(),
                %err,
                "get_session_messages: open failed; backfill renders empty and {UNREAD_TRANSCRIPT_COUNT_NOTE}",
            );
            return SessionHistory::default();
        }
    };
    let mut history = parse_session_messages(file);
    if fold_sidecars {
        let (sidecars, links) = subagent_sidecars(session_id, &path);
        fold_subagent_sidecars(&mut history.messages, sidecars, &links, session_id);
    }
    history
}

/// Insert each dispatch's sidecar frames under the first row its chain
/// answers. Appending them at the end would put them at the newest edge of
/// the resumed window, ahead of the main rows.
///
/// A nested dispatch is named by a call inside its parent's sidecar, never by
/// the transcript, so its chain is walked to the first dispatch the transcript
/// answers and every row is stamped with that card. Resolution happens before
/// any splice, which is what makes the child independent of the parent's read
/// order; a block whose parent body was read then emits inside the row that
/// fired it, and one whose parent was not read follows the owner's anchor.
fn fold_subagent_sidecars(
    messages: &mut Vec<SessionMessage>,
    sidecars: Vec<(String, Vec<SessionMessage>)>,
    links: &HashMap<String, SidecarLink>,
    session_id: &str,
) {
    // Every call an agent's sidecar holds was made under that sidecar's own
    // dispatch: the CLI writes no parent into a sidecar row. The metas carry
    // the same link without the parent's body, which is what keeps a nested
    // sidecar resolvable when its parent fell past the read budget.
    let mut made_under: HashMap<String, String> = HashMap::new();
    for (dispatch, rows) in &sidecars {
        for row in rows {
            for id in tool_use_ids(row) {
                made_under.insert(id.to_owned(), dispatch.clone());
            }
        }
    }
    for link in links.values() {
        let Some(parent) = link.parent_agent.as_deref() else {
            continue;
        };
        let Some(parent_link) = links.get(parent) else {
            continue;
        };
        made_under.insert(link.dispatch.clone(), parent_link.dispatch.clone());
    }
    // Only a transcript row anchors a block; a sidecar folded into another
    // sidecar's rows would nest an expansion inside an expansion. Tool-use
    // ids are unique per call, so a spliced row cannot answer another
    // sidecar's dispatch.
    let answered: HashSet<String> =
        messages.iter().flat_map(answered_dispatches).map(str::to_owned).collect();
    // Group by owner, then splice each owner's tree in the order it ran: a
    // nested block emits at the row carrying its dispatch, so a depth band
    // cannot flatten it. Nesting rides the tool_use ids; only roots follow
    // arrival order.
    let mut folded: HashMap<String, Vec<Block>> = HashMap::new();
    for (dispatch, mut rows) in sidecars {
        let Some(owner) = owning_dispatch(&dispatch, &answered, &made_under) else {
            // No row of the transcript answers the dispatch or any dispatch
            // it was nested under: there is no expansion for these frames.
            tracing::debug!(
                event_name = "subagent_sidecar_unresolved",
                session = %session_id,
                dispatch = %dispatch,
                "subagent sidecar skipped: no dispatch in its chain is answered by the transcript",
            );
            continue;
        };
        for row in &mut rows {
            row.parent_tool_use_id = Some(owner.to_owned());
        }
        folded.entry(owner.to_owned()).or_default().push(Block { dispatch, rows });
    }
    for (owner, mut blocks) in folded {
        // The sidecars arrive newest-first; roots follow arrival, so reverse
        // them. Nesting itself rides the tool_use ids, not the mtimes.
        blocks.reverse();
        // `owning_dispatch` only answers for a dispatch `answered` holds, and
        // `messages` only grows below, so this lookup cannot miss; the guard
        // keeps the splice total.
        let Some(index) = messages.iter().position(|row| answers_dispatch(row, &owner)) else {
            continue;
        };
        let rows = emit_sidecar_tree(blocks);
        messages.splice((index + 1)..=index, rows);
    }
}

/// One sidecar's frames and the dispatch it ran as.
struct Block {
    dispatch: String,
    rows: Vec<SessionMessage>,
}

/// A block as a borrowed view: its dispatch and its rows, so a compose over
/// the selected sidecar sources orders their rows without cloning them.
struct BlockRef<'a> {
    dispatch: &'a str,
    rows: &'a [SessionMessage],
}

/// One owner's blocks in the order the work ran, as `(block, row)` pairs: a
/// block emits its rows in order and each child block after the row naming
/// its dispatch, in that row's tool-use order (a row naming one dispatch
/// places it directly after the row); a block no other names is emitted in its
/// slice position among the blocks no row names (the dispatch sidecar read
/// orders its blocks roots first, so an unplaced nested block follows the roots
/// there). **One ordering for every reader**: the resume fold and the dispatch
/// sidecar read both walk this, so a nested block a row names sits after that
/// row in both; a block no row names follows its reader's block order. The
/// per-block `inline` flags say which blocks a loaded naming row places.
fn emit_sidecar_order(blocks: &[BlockRef<'_>]) -> (Vec<(usize, usize)>, Vec<bool>) {
    let by_dispatch: HashMap<&str, usize> =
        blocks.iter().enumerate().map(|(at, block)| (block.dispatch, at)).collect();
    // A block whose dispatch names another block's row is a child; the rest
    // are roots.
    let mut inline = vec![false; blocks.len()];
    for (at, block) in blocks.iter().enumerate() {
        for row in block.rows {
            for id in tool_use_ids(row) {
                if let Some(&kid) = by_dispatch.get(id)
                    && kid != at
                {
                    inline[kid] = true;
                }
            }
        }
    }
    let mut order = Vec::new();
    let mut emitted = vec![false; blocks.len()];
    for at in (0..blocks.len()).filter(|at| !inline[*at]) {
        emit_block_order(blocks, at, &by_dispatch, &mut emitted, &mut order);
    }
    // A malformed link pair can make a block its own ancestor; it still
    // draws, once, after the roots rather than vanishing.
    for at in 0..blocks.len() {
        emit_block_order(blocks, at, &by_dispatch, &mut emitted, &mut order);
    }
    (order, inline)
}

/// Append one block's rows and the children they carry, in order.
fn emit_block_order(
    blocks: &[BlockRef<'_>],
    at: usize,
    by_dispatch: &HashMap<&str, usize>,
    emitted: &mut [bool],
    order: &mut Vec<(usize, usize)>,
) {
    if emitted[at] {
        return;
    }
    emitted[at] = true;
    for (row_at, row) in blocks[at].rows.iter().enumerate() {
        let mut kids = Vec::new();
        for id in tool_use_ids(row) {
            if let Some(&kid) = by_dispatch.get(id)
                && kid != at
            {
                kids.push(kid);
            }
        }
        order.push((at, row_at));
        for kid in kids {
            emit_block_order(blocks, kid, by_dispatch, emitted, order);
        }
    }
}

/// Emit one owner's blocks, consuming their rows in [`emit_sidecar_order`]'s
/// order without cloning.
fn emit_sidecar_tree(blocks: Vec<Block>) -> Vec<SessionMessage> {
    let (order, _) = {
        let views: Vec<BlockRef<'_>> = blocks
            .iter()
            .map(|block| BlockRef { dispatch: block.dispatch.as_str(), rows: &block.rows })
            .collect();
        emit_sidecar_order(&views)
    };
    // **A block's rows emit in their original order**, so a queue per block
    // hands each row out in the order the pairs name it.
    let mut queues: Vec<std::collections::VecDeque<SessionMessage>> =
        blocks.into_iter().map(|block| block.rows.into()).collect();
    let mut out = Vec::with_capacity(order.len());
    for (at, _) in order {
        if let Some(row) = queues.get_mut(at).and_then(std::collections::VecDeque::pop_front) {
            out.push(row);
        }
    }
    out
}

/// The dispatch whose row a sidecar's frames belong under: the first dispatch
/// in its chain the transcript answers.
fn owning_dispatch<'a>(
    dispatch: &'a str,
    answered: &HashSet<String>,
    made_under: &'a HashMap<String, String>,
) -> Option<&'a str> {
    let mut cursor = dispatch;
    // Bounded, so a pair of sidecars naming each other cannot spin: these
    // links are read off disk rather than built here.
    for _ in 0..=made_under.len() {
        if answered.contains(cursor) {
            return Some(cursor);
        }
        cursor = made_under.get(cursor)?;
    }
    None
}

/// The calls made in `row`.
fn tool_use_ids(row: &SessionMessage) -> impl Iterator<Item = &str> {
    block_field(row, "tool_use", "id")
}

/// The calls `row` answers.
fn answered_dispatches(row: &SessionMessage) -> impl Iterator<Item = &str> {
    block_field(row, "tool_result", "tool_use_id")
}

/// The `field` of every content block of `kind` in `row`.
fn block_field<'a>(
    row: &'a SessionMessage,
    kind: &'static str,
    field: &'static str,
) -> impl Iterator<Item = &'a str> {
    row.message.get("content").and_then(Value::as_array).into_iter().flatten().filter_map(
        move |block| {
            (block.get("type").and_then(Value::as_str) == Some(kind))
                .then(|| block.get(field).and_then(Value::as_str))
                .flatten()
        },
    )
}

/// Whether `row` is the tool result answering `dispatch`.
fn answers_dispatch(row: &SessionMessage, dispatch: &str) -> bool {
    answered_dispatches(row).any(|answered| answered == dispatch)
}

/// How many bytes of sidecar frames one resume reads in total. A session can
/// hold hundreds of sidecars and most of them are older than the window the
/// conversation is cut to, so the read is bounded rather than whole
/// (#1763). Public so a caller charging a held transcript read can state
/// the budget it caps at.
pub const SIDECAR_BUDGET_BYTES: u64 = 8 * 1024 * 1024;

/// A sidecar's own meta: the dispatch its agent ran as, and the agent whose
/// sidecar fired that dispatch.
struct SidecarLink {
    dispatch: String,
    parent_agent: Option<String>,
}

/// The sidecar bodies the budget admitted, and every meta's chain link.
type SidecarRead = (Vec<(String, Vec<SessionMessage>)>, HashMap<String, SidecarLink>);

/// The frames a session's sub-agent sidecars hold, with each sidecar's own
/// dispatch and every meta's chain link. The links are read for all sidecars,
/// not only the ones inside the budget; the fold stamps the rows themselves.
///
/// The CLI writes a sub-agent's own frames to
/// `<session>/subagents/agent-<id>.jsonl` and names the dispatch and its
/// parent agent in the sibling `.meta.json`; neither is in the session
/// transcript, so a resumed conversation drew every card as its dispatch
/// alone until this read folded them in (#1763). Newest sidecars first, up
/// to [`SIDECAR_BUDGET_BYTES`]; a sidecar whose body cannot be read, or
/// falls past the budget, keeps the dispatch alone, while its meta still
/// links a nested child whose body is inside the budget. A meta that cannot
/// be parsed records no link.
fn subagent_sidecars(session_id: &str, transcript: &Path) -> SidecarRead {
    subagent_sidecars_with_budget(session_id, transcript, SIDECAR_BUDGET_BYTES)
}

/// [`subagent_sidecars`] with the read budget given, so the cap is drivable
/// at a size a test can build.
fn subagent_sidecars_with_budget(session_id: &str, transcript: &Path, budget: u64) -> SidecarRead {
    let Some(dir) = transcript.parent() else {
        return (Vec::new(), HashMap::new());
    };
    let sidecar_dir = dir.join(session_id).join("subagents");
    let entries = match fs::read_dir(&sidecar_dir) {
        Ok(entries) => entries,
        // No directory is the ordinary case: the session never dispatched.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), HashMap::new());
        }
        Err(error) => {
            tracing::debug!(
                event_name = "subagent_sidecar_dir_unreadable",
                session = %session_id,
                dir = %sidecar_dir.display(),
                %error,
                "subagent sidecars skipped: the directory could not be read",
            );
            return (Vec::new(), HashMap::new());
        }
    };
    let mut metas: Vec<(PathBuf, std::time::SystemTime)> = entries
        .filter_map(|entry| match entry {
            Ok(entry) => Some(entry),
            Err(error) => {
                tracing::debug!(
                    event_name = "subagent_sidecar_dir_entry_unreadable",
                    session = %session_id,
                    dir = %sidecar_dir.display(),
                    %error,
                    "a subagent sidecar entry was skipped: it could not be read",
                );
                None
            }
        })
        .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.ends_with(".meta.json")))
        .filter_map(|entry| {
            // **Through the path, following a symlink.** The revision that
            // keys a cached read sizes these entries with `fs::metadata`; a
            // link's own timestamp here would order the sidecars by one
            // clock and key them by another, so a retargeted link could
            // change the read's order without moving the revision.
            let modified = match fs::metadata(entry.path()).and_then(|meta| meta.modified()) {
                Ok(modified) => modified,
                Err(error) => {
                    tracing::debug!(
                        event_name = "subagent_sidecar_meta_unreadable",
                        session = %session_id,
                        meta = %entry.path().display(),
                        %error,
                        "subagent sidecar meta skipped: its timestamp could not be read",
                    );
                    return None;
                }
            };
            Some((entry.path(), modified))
        })
        .collect();
    metas.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    let mut budget = budget;
    let mut sidecars = Vec::new();
    let mut links = HashMap::new();
    let mut budget_skipped = 0_usize;
    let mut first_budget_skipped: Option<PathBuf> = None;
    for (meta, _) in metas {
        let Ok(body) = fs::read(&meta) else {
            tracing::debug!(
                event_name = "subagent_sidecar_meta_unreadable",
                session = %session_id,
                meta = %meta.display(),
                "subagent sidecar meta skipped: it could not be read",
            );
            continue;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&body) else {
            tracing::debug!(
                event_name = "subagent_sidecar_meta_unreadable",
                session = %session_id,
                meta = %meta.display(),
                "subagent sidecar meta skipped: it is not JSON",
            );
            continue;
        };
        let Some(dispatch) =
            value.get("toolUseId").and_then(Value::as_str).filter(|id| !id.trim().is_empty())
        else {
            tracing::debug!(
                event_name = "subagent_sidecar_meta_unreadable",
                session = %session_id,
                meta = %meta.display(),
                "subagent sidecar meta skipped: it names no dispatch",
            );
            continue;
        };
        let Some(stem) = meta
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".meta.json"))
        else {
            tracing::debug!(
                event_name = "subagent_sidecar_meta_unreadable",
                session = %session_id,
                meta = %meta.display(),
                "subagent sidecar meta skipped: no sidecar name derives from it",
            );
            continue;
        };
        let agent = stem.strip_prefix("agent-").unwrap_or(stem);
        links.insert(
            agent.to_owned(),
            SidecarLink {
                dispatch: dispatch.to_owned(),
                parent_agent: value.get("parentAgentId").and_then(Value::as_str).map(str::to_owned),
            },
        );
        let sidecar = meta.with_file_name(format!("{stem}.jsonl"));
        let Ok(size) = fs::metadata(&sidecar).map(|info| info.len()) else {
            tracing::debug!(
                event_name = "subagent_sidecar_body_missing",
                session = %session_id,
                sidecar = %sidecar.display(),
                "subagent sidecar skipped: its body is missing",
            );
            continue;
        };
        if size > budget {
            // **Counted, not logged per sidecar.** A spent budget skips every
            // remaining sidecar, so one read of a session holding thirty of
            // them wrote thirty lines for one fact - and a caller repeating
            // the read wrote them again on every pass (measured 2026-12-04:
            // 45,420 lines over 2 min 13 s). The read says it once, with the
            // count, and the first skipped sidecar standing for the rest.
            budget_skipped = budget_skipped.saturating_add(1);
            first_budget_skipped.get_or_insert(sidecar);
            continue;
        }
        budget -= size;
        let Ok(file) = fs::File::open(&sidecar) else {
            tracing::debug!(
                event_name = "subagent_sidecar_body_unreadable",
                session = %session_id,
                sidecar = %sidecar.display(),
                "subagent sidecar skipped: its body could not be opened",
            );
            continue;
        };
        // The fold stamps every row with its owner; the parse leaves the
        // wire's own value alone.
        let rows = parse_session_messages(file).messages;
        sidecars.push((dispatch.to_owned(), rows));
    }
    if budget_skipped > 0 {
        tracing::debug!(
            event_name = "subagent_sidecar_budget_skipped",
            session = %session_id,
            skipped = budget_skipped,
            sidecar = %first_budget_skipped.as_deref().unwrap_or(Path::new("")).display(),
            "subagent sidecars skipped: the resume read's budget is spent",
        );
    }
    (sidecars, links)
}

/// The rows a transcript's messages convert to, typed as the wire sends them
/// and stamped with `session_id`.
///
/// **One conversion for every read of a transcript.** A resume hands these
/// messages over as history and a paging span read hands them over as a page
/// below the window; a second copy of the conversion is how the two would
/// come to type the same row differently.
pub fn messages_from_rows(
    rows: Vec<SessionMessage>,
    session_id: &str,
) -> Vec<forge_primitives::Message> {
    let raw: Vec<Value> = rows
        .into_iter()
        .map(|m| {
            let kind = match m.kind {
                forge_primitives::SessionMessageKind::User => "user",
                forge_primitives::SessionMessageKind::Assistant => "assistant",
                forge_primitives::SessionMessageKind::System => "system",
            };
            serde_json::json!({
                "type": kind,
                "uuid": m.uuid,
                "message": m.message,
                "parent_tool_use_id": m.parent_tool_use_id,
                "timestamp": m.timestamp,
                "tool_use_result": m.tool_use_result,
                "synthetic": m.synthetic,
            })
        })
        .collect();
    let mut messages = crate::replay::synthesize_replay_messages(&raw);
    // The synthesizer leaves the session empty so the caller picks the right
    // value: the resumed session for a resume, the transcript's own for a page.
    for message in &mut messages {
        match message {
            forge_primitives::Message::Assistant { session_id: s, .. }
            | forge_primitives::Message::User { session_id: s, .. }
            | forge_primitives::Message::StopHookSummary { session_id: s, .. }
            | forge_primitives::Message::CompactBoundary { session_id: s, .. }
            | forge_primitives::Message::PermissionDenied { session_id: s, .. }
            | forge_primitives::Message::Notification { session_id: s, .. } => {
                session_id.clone_into(s);
            }
            // The generic system rows the read keeps carry the same field,
            // optional because the CLI omits it on some subtypes.
            forge_primitives::Message::System { session_id: s, .. } => {
                *s = Some(session_id.to_owned());
            }
            _ => {}
        }
    }
    messages
}

/// The file a session id reads from: its project's directory when the caller
/// places it, the first copy named after it otherwise.
fn session_transcript(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
) -> Option<PathBuf> {
    let file_name = format!("{session_id}.jsonl");
    if let Some(dir) = directory {
        let candidate = project_dir_for(config_dir, dir).join(&file_name);
        return candidate.is_file().then_some(candidate);
    }
    try_read_dir(&projects_dir_for(config_dir))?
        .flatten()
        .map(|entry| entry.path().join(&file_name))
        .find(|path| path.is_file())
}

/// The on-disk state a whole-transcript read is a function of.
///
/// **A read repeated under an equal revision returns the same rows**, which
/// is what lets a caller answer a burst of repairs from one parse instead of
/// one per ask. The revision covers every file the read opens: the
/// transcript's own bytes and each sub-agent sidecar's meta and body. A file
/// this does not see cannot change what the read returns.
///
/// A file that cannot be stat'd is left out rather than failing the
/// revision: a read that meets it will report its own skip, and a caller
/// that cannot key a cached answer simply reads fresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptRevision {
    transcript_len: u64,
    transcript_modified: Option<std::time::SystemTime>,
    sidecars: Vec<(std::ffi::OsString, u64, Option<std::time::SystemTime>)>,
    /// **An upper bound on** the sidecar body bytes a read at this revision
    /// can parse: every `.jsonl` in the directory, capped at the budget the
    /// read itself spends. The read opens only bodies whose meta parses and
    /// names a dispatch, so the actual parse can be smaller; a caller that
    /// charges this overestimates, never under.
    sidecar_body_bytes: u64,
}

impl TranscriptRevision {
    /// **An upper bound on** the wire bytes the read behind this revision
    /// parses: the transcript's own file plus every sidecar body the budget
    /// could admit. The read may parse fewer sidecar bodies than this counts
    /// (a meta that does not parse is not opened), so a charge built on it is
    /// a ceiling.
    ///
    /// **A caller holding the read as a cache charges this**, so a held copy
    /// is bounded like the conversation windows are. It is the wire size, not
    /// the heap: a held message costs its JSON plus its structs, so a caller
    /// wanting the heap figure has to allow for that overhead.
    pub fn parsed_bytes(&self) -> u64 {
        self.transcript_len.saturating_add(self.sidecar_body_bytes.min(SIDECAR_BUDGET_BYTES))
    }
}

/// The revision `session_history`'s read was taken at for
/// `(session_id, directory)`, or `None` when there is no file to read.
///
/// **One directory listing and one stat per file**, which is what the
/// sidecar scan itself does before parsing: the revision is cheap beside the
/// read it stands for, and a caller comparing it pays almost nothing for a
/// hit.
pub fn transcript_revision(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
) -> Option<TranscriptRevision> {
    // **The id names the file**, so anything but a uuid is a path this
    // refuses rather than resolves: the same rule the paging read states. A
    // non-uuid id would stat a file name with `..` in it and return a
    // revision for a read `session_history` itself answers empty.
    if !is_valid_uuid(session_id) {
        return None;
    }
    let path = session_transcript(config_dir, session_id, directory)?;
    let info = fs::metadata(&path).ok()?;
    let mut sidecars = Vec::new();
    let mut sidecar_body_bytes = 0_u64;
    // The layout the sidecar read walks: `<project>/<session>/subagents/`.
    let sidecar_dir = path.parent()?.join(session_id).join("subagents");
    if let Ok(entries) = fs::read_dir(&sidecar_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else { continue };
            let is_body = Path::new(name_str)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"));
            if !(name_str.ends_with(".meta.json") || is_body) {
                continue;
            }
            // **Sized through the path, not the entry.** The sidecar read
            // sizes and opens a body with `fs::metadata`, which follows a
            // symlink; `DirEntry::metadata` does not, so a symlinked body
            // would be counted at the link's length and parsed at the
            // target's - charging the held read under what it holds.
            let Ok(meta) = fs::metadata(entry.path()) else { continue };
            if is_body {
                sidecar_body_bytes = sidecar_body_bytes.saturating_add(meta.len());
            }
            sidecars.push((name, meta.len(), meta.modified().ok()));
        }
    }
    // `read_dir` promises no order, and equality is the whole point.
    sidecars.sort_by(|left, right| left.0.cmp(&right.0));
    Some(TranscriptRevision {
        transcript_len: info.len(),
        transcript_modified: info.modified().ok(),
        sidecars,
        sidecar_body_bytes,
    })
}

/// How many bytes of a transcript one paging pass reads before growing, and
/// how wide a single window it takes may be.
///
/// **A page below the window's floor lies near the file's END**: the floor is
/// the oldest frame the window still holds, so the turns above it are the
/// newest rows of a file the session is still writing - some 4,000 rows, a
/// few hundred KB at the rows a transcript writes. The step is what a cold
/// session pays for its first paging request.
///
/// **The cap bounds one WINDOW, not the pass.** A read that comes up short
/// doubles and reads again, so a walk that reaches the cap has read the
/// windows under it as well - up to about twice this, and the anchor search
/// pays the same. What is capped is therefore how far a single window reaches,
/// and past it the transcript is treated as unreadable for paging rather than
/// read whole.
pub const SPAN_STEP_BYTES: u64 = 1024 * 1024;
pub const SPAN_CAP_BYTES: u64 = 64 * 1024 * 1024;

/// How many rows a page's own turn count may ask for.
///
/// Sized from the turns a page is cut into: the heaviest twenty-turn run
/// measured across the eight largest transcripts on the author's machine is
/// 2,799 rows, so 150 a turn asks for 3,000 at the twenty a subscribe carries,
/// which covers every page these transcripts would cut. A page whose turns
/// run heavier comes back short with a cursor to ask below with, rather than
/// converting a window's rows for turns nothing reads.
///
/// **The served hook rows ride inside that figure.** The SessionStart and
/// Setup runs a read now serves are about a seventh of a transcript's hook
/// rows and a few rows a session, so they do not move the 2,799 measurement;
/// a session that fired an unusual number of them is the "comes back short
/// with a cursor" case above, not a lost row.
pub const SPAN_ROWS_PER_TURN: usize = 150;

/// How many rows past a page's own count a cut may step back over, so that it
/// does not open on a result without its call.
///
/// A call and its results are adjacent rows in every transcript measured, so
/// one step is the ordinary case; the room is a short run of them - parallel
/// calls written as several result frames - and a run longer than this ends
/// the step rather than growing the page without bound.
const ROWS_PAST_CUT: usize = 8;

/// Whether a row carries a tool result: the kind of row a cut may not land on,
/// because the call it answers sits just above it in the page below.
fn carries_a_result(row: &SessionMessage) -> bool {
    row.kind == forge_primitives::SessionMessageKind::User
        && row.message.get("content").and_then(Value::as_array).is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
        })
}

/// Read the rows of `session_id`'s transcript that sit strictly before
/// `below`, newest first, up to `rows_wanted` of them.
///
/// **Row-level, on the file's own coordinates.** A page below a window's floor
/// is a running turn's older rows, and the conversation's frame numbering
/// cannot say where they are: a window whose front is a count cut inside a
/// running turn holds frames the CLI streamed and never wrote - thinking-token
/// frames among them - so a numbering that counted those frames cannot be
/// lined up against the file's rows with arithmetic. A row's own byte needs no
/// numbering, so the read works in bytes from an anchor: the row the page
/// above handed back as its cursor, or the file's own end when the walk's
/// first ask names none.
///
/// **Bounded by construction.** The read takes a window of the file, grows it
/// only while the rows it needs are not inside the window it took, and never
/// reads past [`SPAN_CAP_BYTES`]. `None` when the transcript cannot answer for
/// this session: no file, an anchor the file does not carry, an anchor
/// further from the file's end than the cap reaches, or a window that could
/// not be read. The caller answers all of them as the end of the history,
/// which is what a page this read cannot vouch for deserves.
pub fn read_rows(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
    below: Option<&forge_primitives::TranscriptAnchor>,
    rows_wanted: usize,
) -> Option<forge_primitives::TranscriptSpan> {
    read_rows_with(
        config_dir,
        session_id,
        directory,
        below,
        rows_wanted,
        SPAN_STEP_BYTES,
        SPAN_CAP_BYTES,
    )
}

/// [`read_rows`] with the page's own budget in the caller's hands, so the
/// growth, the cap and the search bound can be driven by a test without a
/// transcript of the size the production budget is written for.
fn read_rows_with(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
    below: Option<&forge_primitives::TranscriptAnchor>,
    rows_wanted: usize,
    step: u64,
    cap: u64,
) -> Option<forge_primitives::TranscriptSpan> {
    // The id names the file, so anything but a uuid is a path this refuses
    // rather than resolves.
    if !is_valid_uuid(session_id) {
        return None;
    }
    let path = session_transcript(config_dir, session_id, directory)?;
    let mut file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(
                event_name = "span_read_open_failed",
                %session_id,
                path = %path.display(),
                %err,
                "the transcript could not be opened; the page is answered empty",
            );
            return None;
        }
    };
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    // **Where the read ends.** A named anchor places the window's end at its
    // own row, so the rows read are the ones strictly older than it; no
    // anchor means the file's end, whose rows are the newest the session
    // wrote - the walk's first ask on a window that holds no row to name.
    let end = match below {
        None => len,
        Some(anchor) => resolve_anchor(&mut file, session_id, len, anchor, step, cap)?,
    };

    // **The rows, walked backward from the end.** A window holds the rows just
    // below the byte it ends at; one that comes up short grows rather than
    // walking the file from its start, which on a long transcript is the whole
    // file. The windows meet on row boundaries, so no row is read twice.
    let mut kept: Vec<(SessionMessage, u64)> = Vec::new();
    let mut take = step.min(len).max(1);
    let mut at = end;
    let mut reached_start = false;
    let mut file_first: Option<u64> = None;
    loop {
        let window = match window_ending(&mut file, at, take) {
            Ok(window) => window,
            Err(err) => {
                tracing::warn!(
                    event_name = "span_read_failed",
                    %session_id,
                    from = at.saturating_sub(take),
                    %err,
                    "the transcript window could not be read; the page is answered empty",
                );
                return None;
            }
        };
        let rows: Vec<(SessionMessage, u64)> =
            window_rows(&window).into_iter().filter(|(_, offset)| *offset < at).collect();
        let next_at = rows.first().map(|(_, offset)| *offset);
        if window.from == 0 {
            reached_start = true;
            file_first = next_at;
        }
        // **The count, plus the room a cut steps over.** A cut may land among
        // result rows, and the rows it steps past are deferred to the page
        // below rather than dropped, so a little room past the count is read.
        let wanted = rows_wanted.saturating_add(ROWS_PAST_CUT);
        let room = wanted.saturating_sub(kept.len());
        let mut fresh = rows;
        if fresh.len() > room {
            // The ones nearest the boundary: a page is the newest of the older
            // rows, so what does not fit is left for the page below.
            fresh = fresh.split_off(fresh.len() - room);
        }
        let mut merged = fresh;
        merged.append(&mut kept);
        kept = merged;
        if kept.len() >= rows_wanted || window.from == 0 || take >= cap {
            break;
        }
        take = (take * 2).min(cap);
        at = next_at.unwrap_or(window.from);
        if at == 0 {
            break;
        }
    }

    // The page's own count: the room read past it was the cut's, and what the
    // cut did not need is not served.
    let over = kept.len().saturating_sub(rows_wanted);
    kept.drain(..over);
    // **A page never opens on a result without its call.** The span's oldest
    // row is where the page below stops, so a cut landing among result rows
    // would hand the fold a result whose call it does not carry - drawn with
    // its output nowhere. Those leading result rows are deferred instead: the
    // page below is cut from the call that produced them, which is older, and
    // serves them with it. Nothing is dropped - the row already read is simply
    // the page below's to carry - and a run longer than the room ends the step
    // rather than shortening the page without bound.
    let deferred = kept
        .iter()
        .position(|(row, _)| !carries_a_result(row))
        .map_or(0, |at| at.min(ROWS_PAST_CUT));
    kept.drain(..deferred);
    // The re-appended block, deduped the same way the whole-file read does it.
    // `kept` is oldest-first, so the original copy survives and the later one
    // is dropped.
    let mut seen = std::collections::HashSet::new();
    kept.retain(|(row, _)| !already_kept(&mut seen, &row.uuid));
    // The span runs to the history's start when the read reached the file's
    // own beginning AND the span's oldest row is the first row it found there:
    // a window that reached the start and held no row older than the boundary
    // has nothing left to serve either.
    let exhausted = reached_start
        && file_first.is_none_or(|first| kept.first().is_none_or(|(_, offset)| *offset == first));

    let mut messages = Vec::with_capacity(kept.len());
    let mut offsets = Vec::with_capacity(kept.len());
    for (row, offset) in kept {
        // **One row at a time**, so a row the synthesizer cannot decode is
        // dropped with its own byte rather than shifting every byte after it.
        if let Some(message) = messages_from_rows(vec![row], session_id).into_iter().next() {
            messages.push(message);
            offsets.push(offset);
        }
    }
    Some(forge_primitives::TranscriptSpan { messages, offsets, exhausted })
}

/// Where a read's window ends for a named anchor: the byte its row starts at,
/// seeking when the cursor carries a byte and searching from the file's end
/// when it does not.
///
/// `None` when the anchor cannot be placed - a row the file does not carry, or
/// one further from the end than [`SPAN_CAP_BYTES`] reaches - which the caller
/// answers as the end of the history.
fn resolve_anchor(
    file: &mut fs::File,
    session_id: &str,
    len: u64,
    anchor: &forge_primitives::TranscriptAnchor,
    step: u64,
    cap: u64,
) -> Option<u64> {
    if let Some(offset) = anchor.offset.filter(|offset| *offset <= len) {
        // The verify: a resumed or rewritten transcript carries something else
        // at the byte, and the search below is what answers that.
        if anchor.row.is_empty() || row_at(file, offset).is_some_and(|row| row.uuid == anchor.row) {
            return Some(offset);
        }
    }
    if anchor.row.is_empty() {
        return None;
    }
    let mut take = step.min(len).max(1);
    loop {
        let window = window_ending(file, len, take).ok()?;
        if let Some((_, offset)) =
            window_rows(&window).into_iter().find(|(row, _)| row.uuid == anchor.row)
        {
            return Some(offset);
        }
        if take >= cap || take >= len {
            // **Routine, not forge's own problem.** The frames the CLI
            // streams and never writes carry ids no row holds (a mid-turn
            // queued prompt reaches the file only as an attachment naming
            // it), so a miss is the caller's to walk past rather than a
            // failure here.
            tracing::debug!(
                event_name = "span_read_anchor_unreached",
                %session_id,
                row = %anchor.row,
                len,
                cap,
                "no row in the file names this anchor; the read answers the caller empty",
            );
            return None;
        }
        take = (take * 2).min(cap);
    }
}

/// One window of a transcript file: the bytes read and the byte they start
/// at.
struct Window {
    from: u64,
    bytes: Vec<u8>,
}

/// Read up to `take` bytes ending at `end`, and the byte before the window as
/// well.
///
/// **That one byte is what says whether the window starts on a row.** A window
/// beginning exactly at a row's first byte holds that whole row; one beginning
/// anywhere else holds a fragment of the row before it, and the two are
/// indistinguishable from inside the window.
fn window_ending(file: &mut fs::File, end: u64, take: u64) -> std::io::Result<Window> {
    let from = end.saturating_sub(take).saturating_sub(1);
    let mut bytes = vec![0_u8; usize::try_from(end - from).unwrap_or(0)];
    file.seek(SeekFrom::Start(from))?;
    file.read_exact(&mut bytes)?;
    Ok(Window { from, bytes })
}

/// The rows a window holds, each with the byte it starts at.
///
/// A window whose first byte follows anything but a newline begins inside a
/// row: everything before its next newline is that row's fragment - not a row,
/// and not counted. Every other line is whole.
fn window_rows(window: &Window) -> Vec<(SessionMessage, u64)> {
    // The window's first byte is the one before the window: a newline means
    // the window begins on a row, anything else means it begins inside one.
    let fragment = window.from > 0 && window.bytes.first() != Some(&b'\n');
    let mut rows = Vec::new();
    // A queued prompt is held until its remove row, whose byte is where the
    // row is served: the attachment's own byte is inside the turn the press
    // interrupted. A held row whose remove lies past the window never started
    // in this stretch, so it is dropped rather than served at the press.
    let mut queued = Vec::new();
    let mut at = window.from;
    for line in window.bytes.split(|byte| *byte == b'\n') {
        let start = at;
        at = at.saturating_add(line.len() as u64 + 1);
        if fragment && start == window.from {
            continue;
        }
        let Ok(text) = std::str::from_utf8(line) else { continue };
        let Ok(value) = serde_json::from_str::<Value>(text) else { continue };
        if let Some(remove) = queue_remove_row(&value) {
            rows.push((queued_start_row(&mut queued, &value, remove), start));
            continue;
        }
        let Some((row, _)) = transcript_row(&value) else { continue };
        if is_queued_attachment_row(&value) {
            queued.push(row);
            continue;
        }
        rows.push((row, start));
    }
    rows
}

/// The row that starts at `at`, for the anchored read's verify.
fn row_at(file: &mut fs::File, at: u64) -> Option<SessionMessage> {
    // One line, and a cap so a torn file cannot hand back the rest of itself.
    const LINE_CAP: u64 = 1024 * 1024;
    file.seek(SeekFrom::Start(at)).ok()?;
    let mut bytes = Vec::new();
    std::io::Read::take(&mut *file, LINE_CAP).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    session_row(text.lines().next().unwrap_or_default())
}

/// One line of a transcript as its row, or `None` for a line that is not one.
fn session_row(line: &str) -> Option<SessionMessage> {
    let line = line.trim_end_matches('\r');
    if line.is_empty() {
        return None;
    }
    let value = serde_json::from_str::<Value>(line).ok()?;
    // The queued prompt's row is served at this byte, so an anchor that names
    // it verifies here as well as in a window's row list.
    if let Some(row) = queue_remove_row(&value) {
        return Some(row);
    }
    transcript_row(&value).map(|(row, _)| row)
}

// ---------------------------------------------------------------------------
// On-demand dispatch sidecar read: one dispatch's frames, paged backward.
// ---------------------------------------------------------------------------

/// The rows and cursor a cold seat's dispatch row reads from its sidecar.
pub struct DispatchSidecarRows {
    /// The dispatch's rows, oldest first, stamped with the dispatch id.
    /// **The first `own_count` entries are the dispatch's own main-thread
    /// frames** (its Task/Agent call), prepended ahead of the sidecar rows
    /// and kept out of the page cut and cursor arithmetic.
    pub messages: Vec<forge_primitives::Message>,
    /// How many leading entries of `messages` are the dispatch's own frames.
    pub own_count: usize,
    /// Cursor naming the oldest emitted row whose uuid fits the `u:<uuid>`
    /// grammar when older rows remain in the sidecars, in the `u:<uuid>` form
    /// a dispatch page takes.
    pub cursor: Option<String>,
}

/// The unmodelled field forge's task tracker stamps a sub-agent's dispatch id
/// into on system frames that carry no typed parent; the same key
/// `forge-workspace`'s `DISPATCH_PARENT` names.
const DISPATCH_PARENT: &str = "parent_tool_use_id";

/// One sidecar's meta facts: its body, the agent id its stem names and the
/// chain link [`SidecarLink`] records.
struct DispatchSidecarMeta {
    body: PathBuf,
    agent: String,
    link: SidecarLink,
}

/// Parse one `.meta.json`: the agent id its stem names and the dispatch/parent
/// chain link it records. The same parse [`subagent_sidecars_with_budget`]
/// does, reusing [`SidecarLink`].
fn parse_dispatch_sidecar_meta(meta: &Path, session_id: &str) -> Option<DispatchSidecarMeta> {
    let Ok(body) = fs::read(meta) else {
        tracing::debug!(
            event_name = "dispatch_sidecar_meta_unreadable",
            session = %session_id,
            meta = %meta.display(),
            "dispatch sidecar meta skipped: it could not be read",
        );
        return None;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        tracing::debug!(
            event_name = "dispatch_sidecar_meta_unreadable",
            session = %session_id,
            meta = %meta.display(),
            "dispatch sidecar meta skipped: it is not JSON",
        );
        return None;
    };
    let Some(dispatch) =
        value.get("toolUseId").and_then(Value::as_str).filter(|id| !id.trim().is_empty())
    else {
        tracing::debug!(
            event_name = "dispatch_sidecar_meta_unreadable",
            session = %session_id,
            meta = %meta.display(),
            "dispatch sidecar meta skipped: it names no dispatch",
        );
        return None;
    };
    let Some(stem) = meta
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".meta.json"))
    else {
        tracing::debug!(
            event_name = "dispatch_sidecar_meta_unreadable",
            session = %session_id,
            meta = %meta.display(),
            "dispatch sidecar meta skipped: no sidecar name derives from it",
        );
        return None;
    };
    let agent = stem.strip_prefix("agent-").unwrap_or(stem).to_owned();
    Some(DispatchSidecarMeta {
        body: meta.with_file_name(format!("{stem}.jsonl")),
        agent,
        link: SidecarLink {
            dispatch: dispatch.to_owned(),
            parent_agent: value.get("parentAgentId").and_then(Value::as_str).map(str::to_owned),
        },
    })
}

/// The `.meta.json` naming a sidecar body, derived from its file name the way
/// [`subagent_sidecars_with_budget`] derives the body from its meta.
fn sidecar_meta_path(body: &Path) -> Option<PathBuf> {
    let stem = body.file_name()?.to_str()?.strip_suffix(".jsonl")?;
    Some(body.with_file_name(format!("{stem}.meta.json")))
}

/// The sidecar bodies one dispatch owns: every meta whose `toolUseId` equals
/// `dispatch` (duplicates are possible and all are kept) plus every
/// descendant reached through `parentAgentId` chains. **The parsed metas ride
/// along** so a nested dispatch's call-row read resolves its parent chain
/// from the same metas without rescanning the directory.
///
/// Root files are ordered as [`subagent_sidecars_with_budget`] orders its
/// metas - newest mtime first, then path - and descendants follow in the
/// chain walk. `None` when no meta names `dispatch`.
struct DispatchSidecarSelection {
    bodies: Vec<PathBuf>,
    metas: Vec<DispatchSidecarMeta>,
}

fn dispatch_sidecar_files(
    transcript: &Path,
    session_id: &str,
    dispatch: &str,
) -> Option<DispatchSidecarSelection> {
    let sidecar_dir = transcript.parent()?.join(session_id).join("subagents");
    let entries = match fs::read_dir(&sidecar_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::debug!(
                event_name = "dispatch_sidecar_dir_unreadable",
                session = %session_id,
                dir = %sidecar_dir.display(),
                %error,
                "dispatch sidecar read skipped: the directory could not be read",
            );
            return None;
        }
    };
    let mut metas: Vec<(PathBuf, std::time::SystemTime)> = entries
        .filter_map(|entry| match entry {
            Ok(entry) => Some(entry),
            Err(error) => {
                tracing::debug!(
                    event_name = "dispatch_sidecar_dir_entry_unreadable",
                    session = %session_id,
                    dir = %sidecar_dir.display(),
                    %error,
                    "a dispatch sidecar entry was skipped: it could not be read",
                );
                None
            }
        })
        .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.ends_with(".meta.json")))
        .filter_map(|entry| {
            // Through the path, following a symlink, as the sidecar scan does:
            // the read orders these metas by the same clock it sizes them by.
            let modified = match fs::metadata(entry.path()).and_then(|meta| meta.modified()) {
                Ok(modified) => modified,
                Err(error) => {
                    tracing::debug!(
                        event_name = "dispatch_sidecar_meta_unreadable",
                        session = %session_id,
                        meta = %entry.path().display(),
                        %error,
                        "dispatch sidecar meta skipped: its timestamp could not be read",
                    );
                    return None;
                }
            };
            Some((entry.path(), modified))
        })
        .collect();
    metas.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    let parsed: Vec<DispatchSidecarMeta> = metas
        .into_iter()
        .filter_map(|(meta, _)| parse_dispatch_sidecar_meta(&meta, session_id))
        .collect();
    let mut children: HashMap<String, Vec<usize>> = HashMap::new();
    for (at, sidecar) in parsed.iter().enumerate() {
        if let Some(parent) = sidecar.link.parent_agent.as_deref() {
            children.entry(parent.to_owned()).or_default().push(at);
        }
    }
    let roots: Vec<usize> = parsed
        .iter()
        .enumerate()
        .filter(|(_, sidecar)| sidecar.link.dispatch == dispatch)
        .map(|(at, _)| at)
        .collect();
    if roots.is_empty() {
        return None;
    }
    let mut selected = roots.clone();
    let mut visited: HashSet<usize> = roots.iter().copied().collect();
    let mut queue = roots;
    let mut head = 0;
    while head < queue.len() {
        let at = queue[head];
        head += 1;
        if let Some(kids) = children.get(&parsed[at].agent) {
            for &kid in kids {
                if visited.insert(kid) {
                    selected.push(kid);
                    queue.push(kid);
                }
            }
        }
    }
    let bodies = selected.into_iter().map(|at| parsed[at].body.clone()).collect();
    Some(DispatchSidecarSelection { bodies, metas: parsed })
}

/// The aggregate byte budget one dispatch sidecar read spends across every
/// selected body. **Reuses the resume read's [`SIDECAR_BUDGET_BYTES`]**: a
/// dispatch tree holds as many sidecars as it likes, and N bodies reading
/// their own `SPAN_CAP_BYTES` would multiply that bound by N.
///
/// **Every selected body is admitted with its full first window**
/// (`min(SPAN_STEP_BYTES, len)` bytes, the newest 1 MiB or the whole body
/// when smaller), or the read refuses - logged at debug as
/// `dispatch_sidecar_read_refused` with the session, dispatch and sidecar
/// path - rather than serving a partial tree. Growth of the loaded windows
/// doubles from [`SPAN_STEP_BYTES`] up to [`SPAN_CAP_BYTES`] per body, is
/// charged here, and stops at a body's start, its window cap or a zero
/// grant. Once every nested block is placed and every body with unread bytes
/// holds a loaded row, a spent budget is the read's cut floor: loaded rows
/// still page with cursors, and the read refuses at the first unread frontier
/// it cannot grow across rather than claiming the start. While a nested block
/// is unplaced and another source still holds unread bytes, or a body with
/// unread bytes holds no loaded row, a spent budget refuses the read outright;
/// a nested block no loaded row names is emitted after the roots once every
/// other source has reached its start and its own body has reached its start
/// or holds a loaded row, its own unread rows remaining a frontier; once every
/// body is read it stays there.
struct DispatchSidecarBudget {
    remaining: u64,
}

impl DispatchSidecarBudget {
    fn new(bytes: u64) -> Self {
        Self { remaining: bytes }
    }

    fn remaining(&self) -> u64 {
        self.remaining
    }

    /// Take up to `want` bytes from the budget, answering what was granted.
    fn take(&mut self, want: u64) -> u64 {
        let granted = want.min(self.remaining);
        self.remaining = self.remaining.saturating_sub(granted);
        granted
    }
}

/// One sidecar body, read backward from its end in windows under the paging
/// budget ([`SPAN_STEP_BYTES`] growing to [`SPAN_CAP_BYTES`]). **Every window
/// it reads is charged to the read's aggregate [`DispatchSidecarBudget`]**, so
/// the selected bodies together stay within one bound.
struct SidecarWindowReader {
    file: fs::File,
    at: u64,
    take: u64,
    reached_start: bool,
    can_read_more: bool,
    rows: Vec<SessionMessage>,
    /// Whether the first window's bytes were already charged when the source
    /// was selected, so the first read owes the budget nothing more.
    take_paid: bool,
}

impl SidecarWindowReader {
    /// Open a selected body with its full first window reserved from
    /// `budget`: [`SPAN_STEP_BYTES`] bytes at most, or the whole body when it
    /// is smaller. A body is admitted with its first window whole or not at
    /// all: answers `None` when the remaining budget cannot fund that window
    /// in full, which refuses the read rather than serving a partial tree. An
    /// empty body is admitted with nothing to read and counts as having
    /// reached its start.
    fn open(file: fs::File, len: u64, budget: &mut DispatchSidecarBudget) -> Option<Self> {
        let started = len == 0;
        if started {
            return Some(Self {
                file,
                at: len,
                take: 0,
                reached_start: true,
                can_read_more: false,
                rows: Vec::new(),
                take_paid: false,
            });
        }
        let want = SPAN_STEP_BYTES.min(len);
        if budget.remaining() < want {
            return None;
        }
        let take = budget.take(want);
        Some(Self {
            file,
            at: len,
            take,
            reached_start: false,
            can_read_more: true,
            rows: Vec::new(),
            take_paid: true,
        })
    }

    /// Read the next older window, prepending its rows to `rows` so the
    /// accumulated rows stay oldest first. The bytes the reader reads cover a
    /// contiguous suffix of the body, while the rows it keeps serve each uuid
    /// once: the copy nearest the file's end is kept, older copies are
    /// skipped as they arrive, and rows already loaded are never dropped or
    /// reordered. **A window that parses no whole row while the body's start
    /// is still unread** (a last line longer than the window) leaves `at` at
    /// that window's end and doubles the next window at the same end, so the
    /// line is re-covered whole once the window spans it; a granted window at
    /// [`SPAN_CAP_BYTES`] or a spent budget flips `can_read_more` false
    /// instead. A window reaching byte 0 marks the start reached whether or
    /// not it parsed a row. A read the budget cannot pay for leaves the
    /// window unread and stops growth; the unread bytes stay older rows,
    /// never a claimed start.
    fn read_older(&mut self, budget: &mut DispatchSidecarBudget) -> std::io::Result<()> {
        if !self.can_read_more {
            return Ok(());
        }
        let take = if self.take_paid {
            self.take_paid = false;
            self.take
        } else {
            let take = budget.take(self.take);
            if take == 0 {
                self.can_read_more = false;
                return Ok(());
            }
            self.take = take;
            take
        };
        let window = window_ending(&mut self.file, self.at, take)?;
        let rows: Vec<(SessionMessage, u64)> =
            window_rows(&window).into_iter().filter(|(_, offset)| *offset < self.at).collect();
        let next_at = rows.first().map(|(_, offset)| *offset);
        if window.from == 0 {
            self.reached_start = true;
        }
        if rows.is_empty() && !self.reached_start {
            if take >= SPAN_CAP_BYTES || budget.remaining() == 0 {
                self.can_read_more = false;
            } else {
                self.take = take.saturating_mul(2).min(SPAN_CAP_BYTES);
            }
            return Ok(());
        }
        let mut taken: std::collections::HashSet<String> = self
            .rows
            .iter()
            .filter(|row| !row.uuid.is_empty())
            .map(|row| row.uuid.clone())
            .collect();
        // **A re-appended block is served once, newest copy kept.** A row
        // whose uuid is already loaded, or already taken by a newer row of
        // this window, is an older duplicate and is skipped; loaded rows are
        // never dropped or reordered.
        let mut fresh: Vec<SessionMessage> = Vec::with_capacity(rows.len());
        for (row, _) in rows.into_iter().rev() {
            if row.uuid.is_empty() || taken.insert(row.uuid.clone()) {
                fresh.push(row);
            }
        }
        fresh.reverse();
        fresh.append(&mut self.rows);
        self.rows = fresh;
        if self.reached_start || self.take >= SPAN_CAP_BYTES || budget.remaining() == 0 {
            self.can_read_more = false;
        } else {
            self.take = self.take.saturating_mul(2).min(SPAN_CAP_BYTES);
            self.at = next_at.unwrap_or(window.from);
            if self.at == 0 {
                self.reached_start = true;
                self.can_read_more = false;
            }
        }
        Ok(())
    }
}

/// One selected sidecar body and the dispatch its own meta names.
struct DispatchSidecarSource {
    path: PathBuf,
    dispatch: String,
    is_root: bool,
    reader: SidecarWindowReader,
}

/// One dispatch's composed timeline: the emitted row references in
/// [`emit_sidecar_order`] order, the composed indexes where an unread
/// frontier sits, and the source indexes of non-root blocks no loaded naming
/// row places inline.
struct DispatchComposition<'a> {
    rows: Vec<&'a SessionMessage>,
    /// Sorted composed indexes of each not-yet-reached-start source's first
    /// emitted row; its unread older rows belong immediately before it.
    frontiers: Vec<usize>,
    /// Source indexes of non-root blocks no loaded naming row carries, so a
    /// provisional emission after the roots may relocate once the parent
    /// grows.
    unplaced: Vec<usize>,
}

/// Compose the selected sidecars' rows into one dispatch timeline, in
/// [`emit_sidecar_tree`] order: each nested sidecar block lands directly
/// after the row carrying its dispatch, and roots emit oldest first. The
/// composition reports where each unread source's frontier sits - the
/// composed index of its first loaded row, before which its unread older
/// rows belong - and which non-root blocks the loaded rows do not place
/// inline, so the reader grows the tree before serving a page whose span
/// would straddle a gap.
fn compose_dispatch_blocks<'a>(
    sources: &'a [DispatchSidecarSource],
    block_order: &[usize],
) -> DispatchComposition<'a> {
    let blocks: Vec<BlockRef<'a>> = block_order
        .iter()
        .map(|&at| {
            let source = &sources[at];
            BlockRef { dispatch: source.dispatch.as_str(), rows: source.reader.rows.as_slice() }
        })
        .collect();
    let (order, inline) = emit_sidecar_order(&blocks);
    let mut first_emitted: Vec<Option<usize>> = vec![None; blocks.len()];
    let mut rows = Vec::with_capacity(order.len());
    for (block, row) in order {
        if first_emitted[block].is_none() {
            first_emitted[block] = Some(rows.len());
        }
        rows.push(&blocks[block].rows[row]);
    }
    let mut frontiers: Vec<usize> = block_order
        .iter()
        .enumerate()
        .filter_map(|(at, &source_at)| {
            if sources[source_at].reader.reached_start {
                return None;
            }
            first_emitted[at]
        })
        .collect();
    frontiers.sort_unstable();
    let unplaced: Vec<usize> = block_order
        .iter()
        .enumerate()
        .filter(|&(at, &source_at)| !inline[at] && !sources[source_at].is_root)
        .map(|(_, &source_at)| source_at)
        .collect();
    DispatchComposition { rows, frontiers, unplaced }
}

/// Read one older window for every selected sidecar that still has bytes
/// before its window, charging every window to the read's aggregate budget.
/// A window that parses no whole row doubles at the same end and is re-read
/// on the next growth. An unreadable window makes the selected file
/// unreadable, which the caller answers as `None`.
fn grow_dispatch_sources(
    sources: &mut [DispatchSidecarSource],
    session_id: &str,
    budget: &mut DispatchSidecarBudget,
) -> Option<()> {
    for source in sources {
        if !source.reader.can_read_more {
            continue;
        }
        if let Err(error) = source.reader.read_older(budget) {
            tracing::debug!(
                event_name = "dispatch_sidecar_read_failed",
                session = %session_id,
                sidecar = %source.path.display(),
                %error,
                "dispatch sidecar read skipped: a window could not be read",
            );
            return None;
        }
    }
    Some(())
}

/// Stamp every row the sidecar read serves with the dispatch that owns it:
/// the typed parent on the envelopes, the extras key on the system frames the
/// task tracker stamps (the same split
/// `forge-workspace`'s `attribute_dispatch` makes), and the unmodelled
/// payload key on a generic system frame or an unknown one - every place
/// [`forge_primitives::messages::dispatch_parent`] reads the field. **No
/// wildcard**: a variant added to `Message` has to decide where its parent
/// lives here too.
fn stamp_dispatch_parent(message: &mut forge_primitives::Message, dispatch: &str) {
    use forge_primitives::Message as Frame;
    match message {
        Frame::Assistant { parent_tool_use_id, .. }
        | Frame::User { parent_tool_use_id, .. }
        | Frame::ToolProgress { parent_tool_use_id, .. }
        | Frame::TurnDuration { parent_tool_use_id, .. }
        | Frame::StopHookSummary { parent_tool_use_id, .. }
        | Frame::StreamEvent { parent_tool_use_id, .. } => {
            *parent_tool_use_id = Some(dispatch.to_owned());
        }
        Frame::PermissionDenied { extras, .. }
        | Frame::TaskStarted { extras, .. }
        | Frame::TaskProgress { extras, .. }
        | Frame::TaskUpdated { extras, .. }
        | Frame::TaskNotification { extras, .. }
        | Frame::ThinkingTokens { extras, .. }
        | Frame::BackgroundTasksChanged { extras, .. }
        | Frame::CommandsChanged { extras, .. }
        | Frame::HookStarted { extras, .. }
        | Frame::HookResponse { extras, .. }
        | Frame::HookProgress { extras, .. }
        | Frame::Notification { extras, .. }
        | Frame::CompactBoundary { extras, .. }
        | Frame::VcsStateChanged { extras, .. }
        | Frame::CodeChangePublished { extras, .. }
        | Frame::RateLimitEvent { extras, .. }
        | Frame::CommandLifecycle { extras, .. }
        | Frame::Result { extras, .. }
        | Frame::Error { extras, .. } => {
            extras.insert(DISPATCH_PARENT.to_owned(), Value::String(dispatch.to_owned()));
        }
        Frame::System { data, .. } => stamp_value_parent(data, dispatch),
        Frame::Unknown { raw, .. } => stamp_value_parent(raw, dispatch),
    }
}

/// Stamp the top-level parent key into a raw payload object when it is one;
/// the frames this walks carry JSON objects, and a non-object payload has no
/// top-level field for `dispatch_parent` to read either.
fn stamp_value_parent(payload: &mut Value, dispatch: &str) {
    if let Value::Object(map) = payload {
        map.insert(DISPATCH_PARENT.to_owned(), Value::String(dispatch.to_owned()));
    }
}

/// Whether a row's uuid may name a dispatch cursor: 1 to 64 ASCII
/// alphanumerics or hyphens, the grammar the server's `u:` cursor parser
/// keeps. A row outside it (a `queue-remove-...` with `:` or `.`, or one over
/// 64 chars) is skipped when the page names its oldest cursor-bearing row.
fn cursor_uuid_grammar(uuid: &str) -> bool {
    !uuid.is_empty()
        && uuid.len() <= 64
        && uuid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Convert one page of rows oldest first, stamp the dispatch on each frame,
/// and name the cursor for the page below when older rows remain.
fn fold_dispatch_rows(
    rows: Vec<SessionMessage>,
    older_remain: bool,
    session_id: &str,
    dispatch: &str,
) -> DispatchSidecarRows {
    let mut messages = Vec::new();
    let mut oldest_uuid: Option<String> = None;
    for row in rows {
        let row_uuid = row.uuid.clone();
        let mut converted = messages_from_rows(vec![row], session_id);
        if converted.is_empty() {
            continue;
        }
        if oldest_uuid.is_none() && cursor_uuid_grammar(&row_uuid) {
            oldest_uuid = Some(row_uuid);
        }
        for message in &mut converted {
            stamp_dispatch_parent(message, dispatch);
        }
        messages.extend(converted);
    }
    let cursor = if older_remain { oldest_uuid.map(|uuid| format!("u:{uuid}")) } else { None };
    DispatchSidecarRows { messages, own_count: 0, cursor }
}

/// How many dispatch call-row lookups the bounded memo holds.
const DISPATCH_CALL_ROW_CACHE: usize = 64;

/// One memoised dispatch call-row lookup: the file identity it was read
/// under and the row it answered.
struct DispatchCallRowEntry {
    path: PathBuf,
    length: u64,
    modified: Option<std::time::SystemTime>,
    session_id: String,
    dispatch: String,
    frame: Option<forge_primitives::Message>,
}

impl DispatchCallRowEntry {
    fn matches(
        &self,
        path: &Path,
        length: u64,
        modified: Option<std::time::SystemTime>,
        session_id: &str,
        dispatch: &str,
    ) -> bool {
        self.path == path
            && self.length == length
            && self.modified == modified
            && self.session_id == session_id
            && self.dispatch == dispatch
    }
}

/// The bounded memo of dispatch call-row lookups.
///
/// **Load-earlier pages ask for the same call row on every page.** The main
/// transcript can be large, so streaming it again per page would spend the
/// whole read on a row that has not moved. The key is the file's own length
/// and mtime beside the dispatch id: an appended or rewritten transcript
/// moves it and misses, while a run of pages over one file answers from here.
/// Bounded to [`DISPATCH_CALL_ROW_CACHE`] entries, oldest evicted first.
static DISPATCH_CALL_ROW_CACHE_ENTRIES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::VecDeque<DispatchCallRowEntry>>,
> = std::sync::OnceLock::new();

fn dispatch_call_row_cache()
-> &'static std::sync::Mutex<std::collections::VecDeque<DispatchCallRowEntry>> {
    DISPATCH_CALL_ROW_CACHE_ENTRIES
        .get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::new()))
}

/// How many dispatch parent-chain lookups the bounded memo holds.
const DISPATCH_PARENT_CHAIN_CACHE: usize = 64;

/// The identity a body file carried when a parent-chain lookup read it, so a
/// rewritten or appended body misses the memo.
type BodyIdentity = Option<(u64, Option<std::time::SystemTime>)>;

/// One memoised parent-chain call-row lookup: the sidecar directory identity
/// it was read under, the ancestor bodies it consulted with the identity they
/// carried then, and the frame it answered.
struct DispatchParentChainEntry {
    dir: PathBuf,
    dir_modified: Option<std::time::SystemTime>,
    session_id: String,
    dispatch: String,
    bodies: Vec<(PathBuf, BodyIdentity)>,
    frame: Option<forge_primitives::Message>,
}

impl DispatchParentChainEntry {
    fn matches(
        &self,
        dir: &Path,
        dir_modified: Option<std::time::SystemTime>,
        session_id: &str,
        dispatch: &str,
    ) -> bool {
        self.dir == dir
            && self.dir_modified == dir_modified
            && self.session_id == session_id
            && self.dispatch == dispatch
            && self.bodies.iter().all(|(path, identity)| *identity == body_identity(path))
    }
}

/// The bounded memo of dispatch parent-chain lookups.
///
/// **Store-path pages ask for the same nested call row on every page.** The
/// sidecar directory's metas are re-read only when its mtime moves or a body
/// the lookup consulted changes; a run of pages over one directory answers
/// from here. Bounded to [`DISPATCH_PARENT_CHAIN_CACHE`] entries, oldest
/// evicted first.
static DISPATCH_PARENT_CHAIN_CACHE_ENTRIES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::VecDeque<DispatchParentChainEntry>>,
> = std::sync::OnceLock::new();

fn dispatch_parent_chain_cache()
-> &'static std::sync::Mutex<std::collections::VecDeque<DispatchParentChainEntry>> {
    DISPATCH_PARENT_CHAIN_CACHE_ENTRIES
        .get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::new()))
}

fn body_identity(path: &Path) -> BodyIdentity {
    fs::metadata(path).ok().map(|metadata| (metadata.len(), metadata.modified().ok()))
}

/// How many times the parent-chain lookup read the sidecar meta directory, so
/// a test can prove the memo skips the rescan.
#[cfg(test)]
static DISPATCH_PARENT_CHAIN_META_SCANS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
fn dispatch_parent_chain_meta_scans() -> usize {
    DISPATCH_PARENT_CHAIN_META_SCANS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The dispatch's own Task/Agent call frame: the main transcript's call row,
/// else the parent chain's sidecar rows for a nested dispatch, the same read
/// the sidecar path prepends. A store page born without the call frame asks
/// for it here, and falls through to the sidecar only when that read finds
/// none.
///
/// `None` when the session id is malformed, the dispatch id is blank, the
/// transcript is absent, or neither the main transcript nor the parent chain
/// names the dispatch.
pub fn dispatch_call_frame(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
    dispatch: &str,
) -> Option<forge_primitives::Message> {
    if !is_valid_uuid(session_id) || dispatch.trim().is_empty() {
        return None;
    }
    let transcript = session_transcript(config_dir, session_id, directory)?;
    dispatch_own_call_frame(&transcript, session_id, dispatch, None)
}

/// The dispatch's own Task/Agent call frame: the main transcript first, then
/// the parent chain's sidecar rows for a nested dispatch whose call the main
/// transcript does not carry. `metas` are the sidecar metas a caller already
/// parsed (the sidecar read's selection), so a nested resolution does not
/// rescan the meta directory.
fn dispatch_own_call_frame(
    transcript: &Path,
    session_id: &str,
    dispatch: &str,
    metas: Option<&[DispatchSidecarMeta]>,
) -> Option<forge_primitives::Message> {
    dispatch_call_row(transcript, session_id, dispatch)
        .or_else(|| dispatch_parent_chain_call_row(transcript, session_id, dispatch, metas))
}

/// The dispatch's own Task/Agent call frame in a file, when the file carries
/// it: the assistant row holding a `Task`/`Agent` tool_use whose id is the
/// dispatch. A cold page prepends it so the expanded row keeps the brief and
/// model it launched with; it is never part of the page cut or cursor
/// arithmetic.
///
/// **Streamed line by line, parsing only lines that mention `dispatch`**:
/// the main transcript can be large and the one row this wants usually names
/// the dispatch it looks for. Repeated lookups against the same file version
/// answer from the bounded memo above rather than walking it again.
fn dispatch_call_row(
    transcript: &Path,
    session_id: &str,
    dispatch: &str,
) -> Option<forge_primitives::Message> {
    let metadata = fs::metadata(transcript).ok()?;
    let length = metadata.len();
    let modified = metadata.modified().ok();
    {
        let cache =
            dispatch_call_row_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cache
            .iter()
            .find(|entry| entry.matches(transcript, length, modified, session_id, dispatch))
        {
            return entry.frame.clone();
        }
    }
    let frame = scan_dispatch_call_row(transcript, session_id, dispatch);
    let mut cache =
        dispatch_call_row_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= DISPATCH_CALL_ROW_CACHE {
        cache.pop_front();
    }
    cache.push_back(DispatchCallRowEntry {
        path: transcript.to_path_buf(),
        length,
        modified,
        session_id: session_id.to_owned(),
        dispatch: dispatch.to_owned(),
        frame: frame.clone(),
    });
    frame
}

/// The nested dispatch's own Task/Agent call frame, resolved from the parent
/// chain's sidecar rows when the main transcript does not carry it: a nested
/// call is written by the parent agent into its own sidecar, not to the
/// session's transcript. Walks from each sidecar meta naming `dispatch` up
/// through `parentAgentId` and reads each ancestor body for the call row.
/// **A sidecar read passes the metas it already parsed**, so the meta
/// directory is not rescanned per nested page; a store-path lookup memoises
/// its answer under the directory's mtime and the consulted bodies'
/// identities, and the body lookup itself is memoised by
/// [`dispatch_call_row`].
fn dispatch_parent_chain_call_row(
    transcript: &Path,
    session_id: &str,
    dispatch: &str,
    parsed_metas: Option<&[DispatchSidecarMeta]>,
) -> Option<forge_primitives::Message> {
    if let Some(metas) = parsed_metas {
        return resolve_parent_chain_call_row(metas, session_id, dispatch, None);
    }
    let sidecar_dir = transcript.parent()?.join(session_id).join("subagents");
    let Ok(metadata) = fs::metadata(&sidecar_dir) else {
        return None;
    };
    let dir_modified = metadata.modified().ok();
    {
        let cache =
            dispatch_parent_chain_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cache
            .iter()
            .find(|entry| entry.matches(&sidecar_dir, dir_modified, session_id, dispatch))
        {
            return entry.frame.clone();
        }
    }
    let metas = read_dispatch_parent_chain_metas(&sidecar_dir, session_id)?;
    let mut bodies = Vec::new();
    let frame = resolve_parent_chain_call_row(&metas, session_id, dispatch, Some(&mut bodies));
    let mut cache =
        dispatch_parent_chain_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= DISPATCH_PARENT_CHAIN_CACHE {
        cache.pop_front();
    }
    cache.push_back(DispatchParentChainEntry {
        dir: sidecar_dir,
        dir_modified,
        session_id: session_id.to_owned(),
        dispatch: dispatch.to_owned(),
        bodies,
        frame: frame.clone(),
    });
    frame
}

/// Read and parse every sidecar meta in `sidecar_dir`.
fn read_dispatch_parent_chain_metas(
    sidecar_dir: &Path,
    session_id: &str,
) -> Option<Vec<DispatchSidecarMeta>> {
    #[cfg(test)]
    DISPATCH_PARENT_CHAIN_META_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let entries = fs::read_dir(sidecar_dir).ok()?;
    Some(
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".meta.json"))
            })
            .filter_map(|meta| parse_dispatch_sidecar_meta(&meta, session_id))
            .collect(),
    )
}

/// Walk a parsed meta set for the nested call row a dispatch's parent chain
/// carries; `bodies`, when given, records each ancestor body consulted and the
/// identity it carried at the read.
fn resolve_parent_chain_call_row(
    metas: &[DispatchSidecarMeta],
    session_id: &str,
    dispatch: &str,
    mut bodies: Option<&mut Vec<(PathBuf, BodyIdentity)>>,
) -> Option<forge_primitives::Message> {
    let roots: Vec<&DispatchSidecarMeta> =
        metas.iter().filter(|meta| meta.link.dispatch == dispatch).collect();
    for root in roots {
        let mut parent = root.link.parent_agent.clone();
        let mut visited: HashSet<String> = HashSet::new();
        while let Some(agent) = parent.take() {
            if !visited.insert(agent.clone()) {
                break;
            }
            let Some(meta) = metas.iter().find(|meta| meta.agent == agent) else {
                break;
            };
            if let Some(recorded) = bodies.as_deref_mut() {
                recorded.push((meta.body.clone(), body_identity(&meta.body)));
            }
            if let Some(frame) = dispatch_call_row(&meta.body, session_id, dispatch) {
                return Some(frame);
            }
            parent.clone_from(&meta.link.parent_agent);
        }
    }
    None
}

/// The uncached scan behind [`dispatch_call_row`].
fn scan_dispatch_call_row(
    transcript: &Path,
    session_id: &str,
    dispatch: &str,
) -> Option<forge_primitives::Message> {
    use std::io::BufRead as _;
    let file = fs::File::open(transcript).ok()?;
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else {
            break;
        };
        if !line.contains(dispatch) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let carries = value
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(Value::as_array)
            .is_some_and(|blocks| {
                blocks.iter().any(|block| {
                    block.get("type").and_then(Value::as_str) == Some("tool_use")
                        && block.get("id").and_then(Value::as_str) == Some(dispatch)
                        && matches!(
                            block.get("name").and_then(Value::as_str),
                            Some("Task" | "Agent")
                        )
                })
            });
        if !carries {
            continue;
        }
        let Some(row) = session_row(&line) else {
            continue;
        };
        return messages_from_rows(vec![row], session_id).into_iter().next();
    }
    None
}

/// Read one dispatch's sidecar rows on demand for a seat the server holds no
/// memory copy of.
///
/// Resolves the session's transcript through [`session_transcript`], selects
/// the sidecars one dispatch owns through `toolUseId` and `parentAgentId`
/// links ([`dispatch_sidecar_files`]), and reads the selected bodies backward
/// from their ends under [`SPAN_STEP_BYTES`] and [`SPAN_CAP_BYTES`]. `before`
/// is a bare uuid - the `u:` form's value, never the prefixed cursor - and
/// the read serves `rows_wanted` rows strictly older than it, oldest first.
/// A nested sidecar's frames are emitted at the row that carried its
/// dispatch; roots emit oldest first. `cursor` names the oldest emitted row
/// whose uuid fits the `u:<uuid>` grammar, in `u:<uuid>` form, when older
/// rows remain in the files.
///
/// **The selected bodies share one aggregate byte budget**
/// ([`SIDECAR_BUDGET_BYTES`]): every selected body is admitted with its full
/// first window (`min(SPAN_STEP_BYTES, len)` bytes - the newest 1 MiB, or the
/// whole body when smaller) or the read refuses rather than serving a
/// partial tree. Window growth doubles from [`SPAN_STEP_BYTES`] up to
/// [`SPAN_CAP_BYTES`] per body, is charged to that budget, and stops at a
/// body's start, its window cap or a zero grant. A spent budget is a cut
/// floor for the unread portions of the selected bodies rather than a claimed
/// start.
///
/// **Every served page is a gap-free slice of the dispatch's full timeline.**
/// The read never serves a page that straddles a source's unread frontier -
/// the composed index of its first loaded row - nor a page whose top
/// boundary sits on one. A page's top boundary is the `before` row's
/// composed index when that row resolves, or the newest end when `before` is
/// absent or cannot be resolved:
///
/// - **`rows_wanted` is a soft budget**: the cursor extension widens the page
///   past it when the served rows carry no cursor-bearing row and older rows
///   remain, until one is included, the start is reached, or a frontier
///   blocks the backward scan.
/// - A source with unread bytes and no loaded row grows first, and so does a
///   non-root block the loaded rows do not yet place inline while any other
///   source holds unread bytes.
/// - Touching a frontier grows the tree first. When growth cannot proceed, a
///   page whose span holds an interior frontier is cut at the newest frontier
///   inside the span: its oldest served row names the cursor when the fold
///   keeps it and its uuid fits the grammar (a row the fold drops cannot
///   mint a cursor); a top boundary on a frontier refuses; when the cut page
///   names no cursor and no cursor-bearing row is reachable without stepping
///   past the frontier into its unread older rows, the read refuses. Older
///   rows never remain without a cursor unless no cursor-bearing row is
///   reachable without stepping past a frontier into its unread older rows.
///
/// `None` when the session id is not a valid uuid, `before` is empty, the
/// session transcript is missing, no meta names `dispatch`, a selected meta
/// or body is unreadable, the aggregate byte budget cannot give every
/// selected body its first read window, a nested block stays unplaced while
/// another source holds unread bytes, or a body with unread bytes holds no
/// loaded row, and the aggregate budget cannot grow the tree, a page's top
/// boundary lands on an unread frontier that cannot grow, or older rows
/// remain with no cursor-bearing row reachable without stepping past a
/// frontier into its unread older rows within the loaded windows and the
/// aggregate byte budget. A `before` the sidecars cannot resolve serves the
/// newest sidecar rows rather than failing: a wire-only store frame or an
/// unknown uuid falls back to the newest page, and the client's identity join
/// deduplicates the overlap.
pub fn dispatch_sidecar_rows(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
    dispatch: &str,
    before: Option<&str>,
    rows_wanted: usize,
) -> Option<DispatchSidecarRows> {
    dispatch_sidecar_rows_with_budget(
        config_dir,
        session_id,
        directory,
        dispatch,
        before,
        rows_wanted,
        SIDECAR_BUDGET_BYTES,
    )
}

/// [`dispatch_sidecar_rows`] with the aggregate byte budget given, so the
/// bound is drivable at a size a test can build. A budget too small to admit
/// every selected body's first window in full refuses the read. Touching an
/// unread frontier grows the selected bodies first; when growth cannot
/// proceed the page cuts at the newest interior frontier or refuses at a
/// top-boundary frontier, and a page whose older rows carry no cursor-bearing
/// row refuses rather than looking complete.
fn dispatch_sidecar_rows_with_budget(
    config_dir: &Path,
    session_id: &str,
    directory: Option<&str>,
    dispatch: &str,
    before: Option<&str>,
    rows_wanted: usize,
    budget_bytes: u64,
) -> Option<DispatchSidecarRows> {
    if !is_valid_uuid(session_id) {
        return None;
    }
    if before.is_some_and(|uuid| uuid.trim().is_empty()) {
        return None;
    }
    let transcript = session_transcript(config_dir, session_id, directory)?;
    let selection = dispatch_sidecar_files(&transcript, session_id, dispatch)?;
    let files = selection.bodies;
    let own_frame =
        dispatch_own_call_frame(&transcript, session_id, dispatch, Some(&selection.metas));
    let mut budget = DispatchSidecarBudget::new(budget_bytes);
    let mut sources: Vec<DispatchSidecarSource> = Vec::with_capacity(files.len());
    for body in files {
        let meta_path = sidecar_meta_path(&body)?;
        let meta = parse_dispatch_sidecar_meta(&meta_path, session_id)?;
        let file = match fs::File::open(&body) {
            Ok(file) => file,
            Err(error) => {
                tracing::debug!(
                    event_name = "dispatch_sidecar_body_unreadable",
                    session = %session_id,
                    sidecar = %body.display(),
                    %error,
                    "dispatch sidecar read skipped: its body could not be opened",
                );
                return None;
            }
        };
        let len = match file.metadata() {
            Ok(metadata) => metadata.len(),
            Err(error) => {
                tracing::debug!(
                    event_name = "dispatch_sidecar_body_unreadable",
                    session = %session_id,
                    sidecar = %body.display(),
                    %error,
                    "dispatch sidecar read skipped: its body could not be sized",
                );
                return None;
            }
        };
        let Some(reader) = SidecarWindowReader::open(file, len, &mut budget) else {
            // **A partial tree is never served.** Every selected body's first
            // window must be admitted; a body the budget cannot admit refuses
            // the read so the skipped descendants' inline rows are never
            // silently dropped from every page.
            tracing::debug!(
                event_name = "dispatch_sidecar_read_refused",
                session = %session_id,
                dispatch = %dispatch,
                sidecar = %body.display(),
                "dispatch sidecar read refused: the aggregate byte budget cannot give every selected body its full first read window",
            );
            return None;
        };
        sources.push(DispatchSidecarSource {
            path: body,
            dispatch: meta.link.dispatch.clone(),
            is_root: meta.link.dispatch == dispatch,
            reader,
        });
    }
    // Roots emit oldest first, the reverse of the file list's newest-mtime
    // order, matching the fold's block order; nested sidecars follow and
    // emit_sidecar_tree places each at the row that carried its dispatch.
    let mut block_order: Vec<usize> = Vec::with_capacity(sources.len());
    block_order.extend(
        sources.iter().enumerate().rev().filter(|(_, source)| source.is_root).map(|(at, _)| at),
    );
    block_order
        .extend(sources.iter().enumerate().filter(|(_, source)| !source.is_root).map(|(at, _)| at));
    loop {
        let composition = compose_dispatch_blocks(&sources, &block_order);
        let composed = &composition.rows;
        let can_grow = sources.iter().any(|source| source.reader.can_read_more);
        // **Placement is final before any page is served.** A non-root block
        // no loaded naming row places inline is provisionally emitted after
        // the roots while another source still holds unread bytes, and a
        // source with unread bytes and no loaded row has not been read yet;
        // either grows first, or the read refuses when growth cannot proceed.
        let pending = composition.unplaced.iter().any(|&at| {
            sources
                .iter()
                .enumerate()
                .any(|(other, source)| other != at && !source.reader.reached_start)
        }) || sources
            .iter()
            .any(|source| !source.reader.reached_start && source.reader.rows.is_empty());
        if pending {
            if can_grow {
                grow_dispatch_sources(&mut sources, session_id, &mut budget)?;
                continue;
            }
            return None;
        }
        let candidate_len = match before {
            None => composed.len(),
            Some(uuid) => match composed.iter().rposition(|row| row.uuid.as_str() == uuid) {
                Some(at) => at,
                None if can_grow => {
                    grow_dispatch_sources(&mut sources, session_id, &mut budget)?;
                    continue;
                }
                // **A cursor the sidecar cannot resolve serves the newest
                // sidecar rows.** A wire-only store frame (one the sidecar
                // never wrote) or an unknown uuid falls back to the newest
                // page rather than answering unavailable; the client joins
                // by frame identity and deduplicates the overlap.
                None => composed.len(),
            },
        };
        // **A page never straddles a frontier, and its top boundary is never
        // a frontier.** The read grows across a touched frontier first, and
        // refuses when growth cannot proceed.
        if composition.frontiers.binary_search(&candidate_len).is_ok() {
            if can_grow {
                grow_dispatch_sources(&mut sources, session_id, &mut budget)?;
                continue;
            }
            return None;
        }
        let all_reached_start = sources.iter().all(|source| source.reader.reached_start);
        if candidate_len < rows_wanted && !all_reached_start && can_grow {
            grow_dispatch_sources(&mut sources, session_id, &mut budget)?;
            continue;
        }
        let mut start = candidate_len.saturating_sub(rows_wanted);
        // **A page never straddles a frontier.** When an interior frontier
        // falls inside the span, the read grows across it first; when growth
        // cannot proceed, the page is cut at the newest frontier inside the
        // span, whose oldest served row names the next cursor when the fold
        // keeps it and its uuid fits the grammar; when it names none and no
        // cursor-bearing row is reachable without stepping past the frontier
        // into its unread older rows, the read refuses.
        if let Some(&f) =
            composition.frontiers.iter().filter(|&&f| f > start && f < candidate_len).max()
        {
            if can_grow {
                grow_dispatch_sources(&mut sources, session_id, &mut budget)?;
                continue;
            }
            start = f;
        }
        // **Never claim completion while older rows exist.** The cursor and
        // the completion decision are made on the folded rows this page
        // serves, never on the raw row uuids: a row conversion drops cannot
        // mint a cursor, so a page whose served rows carry no cursor-grammar
        // identity extends backward over older rows until one does or the
        // sidecar's start is reached; when older rows still exist past the
        // loaded windows, grow the read to include them.
        loop {
            let older_remain = start > 0 || !all_reached_start;
            let page_rows: Vec<SessionMessage> =
                composed[start..candidate_len].iter().map(|row| (*row).clone()).collect();
            let mut rows = fold_dispatch_rows(page_rows, older_remain, session_id, dispatch);
            if !older_remain || rows.cursor.is_some() {
                // **Own frames are prepended to every page that carries any**;
                // an earlier-page ask that reached the sidecar's start stays
                // empty, so it carries none.
                if (before.is_none() || !rows.messages.is_empty())
                    && let Some(frame) = &own_frame
                {
                    rows.messages.insert(0, frame.clone());
                    rows.own_count = 1;
                }
                return Some(rows);
            }
            if start > 0 {
                // **The cursor extension never steps past a frontier into its
                // unread older rows.**
                if composition.frontiers.binary_search(&start).is_ok() {
                    break;
                }
                start -= 1;
                continue;
            }
            break;
        }
        if can_grow {
            grow_dispatch_sources(&mut sources, session_id, &mut budget)?;
            continue;
        }
        // **A read that cannot reach a cursor-bearing row and cannot grow past
        // its window refuses rather than answering a page that looks like the
        // end.** The store guard falls through to here for the same reason.
        return None;
    }
}

// ---------------------------------------------------------------------------
// Lite read - head + tail metadata extraction without full-file scan.
// ---------------------------------------------------------------------------

/// Head / tail snapshot of a session file - enough to recover all
/// [`SDKSessionInfo`] fields without a full scan. The `tag` field is
/// populated by a separate streaming line-scan because tag rows can
/// appear anywhere in the file (start-of-file at spawn, mid-file via
/// `/new` re-tag) and the head + tail windows miss both cases on
/// large transcripts.
struct LiteSessionFile {
    mtime: u64,
    size: u64,
    head: String,
    tail: String,
    tag: Option<String>,
}

/// Open a session file, stat it, read at most [`LITE_READ_BUF_SIZE`]
/// bytes from the head and the same from the tail. For files smaller
/// than the buffer, `tail == head` (single read). Returns `None` on
/// any I/O error or for empty files.
///
/// The tag scan that follows is NOT bounded by that buffer - it reads
/// the file end to end, so this is a lite read of the metadata and a
/// full read of the bytes. See [`scan_tag_from`].
///
/// Each `.ok()?` early return logs at debug level naming the step
/// that failed - without these, the session picker silently drops
/// sessions whose files have permission errors / are mid-truncation
/// / have a bad fd, which presents to the user as missing sessions
/// with no triage signal.
fn read_session_lite(
    path: &Path,
    cache: Option<&SessionTagCache>,
    scan_tag: bool,
) -> Option<LiteSessionFile> {
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            tracing::debug!(target: crate::logging::targets::CATALOG_SCAN, path = %path.display(), error = %e, step = "open", "lite-read failed");
            return None;
        }
    };
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(e) => {
            tracing::debug!(target: crate::logging::targets::CATALOG_SCAN, path = %path.display(), error = %e, step = "metadata", "lite-read failed");
            return None;
        }
    };
    let size = meta.len();
    if size == 0 {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

    let head_len = usize::try_from(LITE_READ_BUF_SIZE.min(size)).unwrap_or(usize::MAX);
    let mut head_bytes = vec![0u8; head_len];
    let read = match file.read(&mut head_bytes) {
        Ok(n) => n,
        Err(e) => {
            tracing::debug!(target: crate::logging::targets::CATALOG_SCAN, path = %path.display(), error = %e, step = "read_head", "lite-read failed");
            return None;
        }
    };
    head_bytes.truncate(read);
    if head_bytes.is_empty() {
        return None;
    }
    let head = String::from_utf8_lossy(&head_bytes).into_owned();

    let tail = if size <= LITE_READ_BUF_SIZE {
        head.clone()
    } else {
        let tail_offset = size - LITE_READ_BUF_SIZE;
        if let Err(e) = file.seek(SeekFrom::Start(tail_offset)) {
            tracing::debug!(target: crate::logging::targets::CATALOG_SCAN, path = %path.display(), error = %e, step = "seek_tail", "lite-read failed");
            return None;
        }
        let mut tail_bytes = vec![0u8; usize::try_from(LITE_READ_BUF_SIZE).unwrap_or(usize::MAX)];
        let read = match file.read(&mut tail_bytes) {
            Ok(n) => n,
            Err(e) => {
                tracing::debug!(target: crate::logging::targets::CATALOG_SCAN, path = %path.display(), error = %e, step = "read_tail", "lite-read failed");
                return None;
            }
        };
        tail_bytes.truncate(read);
        String::from_utf8_lossy(&tail_bytes).into_owned()
    };

    // The tag scan is the whole file. A caller that wants only the title
    // passes `false` and is not billed for the bytes that scan would read.
    let tag = if scan_tag {
        match tag_of(path, &mut file, size, cache) {
            Ok(tag) => tag,
            Err(e) => {
                tracing::debug!(target: crate::logging::targets::CATALOG_SCAN, path = %path.display(), error = %e, step = "seek_tag_scan", "lite-read tag-scan failed; resume will treat as untagged");
                None
            }
        }
    } else {
        None
    };

    Some(LiteSessionFile { mtime, size, head, tail, tag })
}

/// The last tag `path`'s transcript carries, with the read error
/// [`read_session_lite`] turns into "untagged" handed back as one: a
/// caller that has to tell an unreadable transcript from an untagged one
/// cannot use the lite read.
///
/// `size` is the file's length, `file` is positioned by this call, and
/// `cache` resumes the scan where the previous one stopped - a shrunk
/// file was truncated or replaced, so the whole thing is read again.
pub(crate) fn tag_of(
    path: &Path,
    file: &mut fs::File,
    size: u64,
    cache: Option<&SessionTagCache>,
) -> std::io::Result<Option<String>> {
    Ok(tag_and_project_of(path, file, size, cache)?.0)
}

/// The last tag AND the project its row names, with the same cache and
/// read-error behaviour as [`tag_of`]. A thread resume uses the project
/// to tell this project's session from another project's in a directory
/// both compose to.
pub(crate) fn tag_and_project_of(
    path: &Path,
    file: &mut fs::File,
    size: u64,
    cache: Option<&SessionTagCache>,
) -> std::io::Result<(Option<String>, Option<String>)> {
    let carried = cache
        .and_then(|c| c.get(path))
        .filter(|prior| prior.scanned_len <= size)
        .unwrap_or_default();
    file.seek(SeekFrom::Start(carried.scanned_len))?;
    let (tag, project, state) = scan_tag_from(BufReader::new(&mut *file), Some(carried));
    if let Some(cache) = cache {
        cache.put(path, state);
    }
    Ok((tag, project))
}

/// What a tag scan learned about one transcript, and how far into it the
/// answer is known to hold.
///
/// `scanned_len` is the offset just past the last newline the scan
/// consumed, NOT the file's length. Any trailing bytes with no newline
/// are a line the writer had not finished, so they are deliberately not
/// credited: the next scan re-reads that line from its true start. That
/// is what makes `scanned_len` a line boundary by construction, and a
/// line therefore cannot straddle it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionTagScan {
    /// The last tag among the complete lines below `scanned_len`.
    pub tag: Option<String>,
    /// The project the last tag row names, when it carries one. Absent on
    /// a row written before the field existed, and on a cache entry
    /// persisted before it did.
    #[serde(default)]
    pub project: Option<String>,
    pub scanned_len: u64,
}

/// Carries the previous run's tag scans into this one and collects what
/// changed, so the whole catalog costs one store read up front and one
/// store write at the end rather than a transaction per transcript.
///
/// Owned by the caller because this crate has no store of its own: whoever
/// has the database fills it, passes it to [`list_sessions`], and persists
/// [`SessionTagCache::updates`] afterwards.
#[derive(Debug, Default)]
pub struct SessionTagCache {
    prior: std::collections::HashMap<String, SessionTagScan>,
    updated: std::sync::Mutex<Vec<(String, SessionTagScan)>>,
}

impl SessionTagCache {
    pub fn new(prior: std::collections::HashMap<String, SessionTagScan>) -> Self {
        Self { prior, updated: std::sync::Mutex::new(Vec::new()) }
    }

    fn get(&self, path: &Path) -> Option<SessionTagScan> {
        self.prior.get(path.to_str()?).cloned()
    }

    /// Whether this transcript carried `wanted` at its last scan, when the
    /// file has not changed since. `None` when the tag is not known - nothing
    /// is cached, or the entry is behind the file on disk, where a `/new`
    /// re-tag can land - so the caller reads the file rather than deciding.
    fn carries_tag(&self, path: &Path, wanted: &str) -> Option<bool> {
        // The cache first: a path it has never seen costs no metadata call on
        // a cold listing.
        let held = self.get(path)?;
        let size = std::fs::metadata(path).ok()?.len();
        (held.scanned_len == size).then(|| held.tag.as_deref() == Some(wanted))
    }

    fn put(&self, path: &Path, scan: SessionTagScan) {
        let Some(key) = path.to_str() else { return };
        // Unchanged files re-derive the entry they already had; writing it
        // back would rewrite the whole table on every boot.
        if self.prior.get(key) == Some(&scan) {
            return;
        }
        if let Ok(mut updated) = self.updated.lock() {
            updated.push((key.to_owned(), scan));
        }
    }

    /// Entries whose scan moved this run, for the caller to persist.
    pub fn updates(&self) -> Vec<(String, SessionTagScan)> {
        self.updated.lock().map(|u| u.clone()).unwrap_or_default()
    }
}

/// Return the value of the LAST `{"type":"tag"}` row's `"tag"` field.
/// Empty strings are filtered. `None` when no tag row is present or any
/// read errors out.
///
/// Last-wins semantics: a `/new` re-tag appended later in the
/// transcript supersedes the original spawn tag.
///
/// Reads into one reused buffer rather than over `BufRead::lines`,
/// whose per-line `String` is pure overhead here: this runs over every
/// byte of every transcript in the catalog on the boot path, and the
/// tag rows it is looking for are a handful of lines in gigabytes.
///
/// `carried` is the answer a previous scan reached
/// at its own `scanned_len`, which stands unless these bytes hold a
/// later tag - last-wins makes that sound, since every line here follows
/// every line the carried answer was computed over.
///
/// Returns the tag INCLUDING any trailing unterminated line, which is
/// what a whole-file scan has always reported, alongside the state to
/// cache, which excludes it.
fn scan_tag_from<R: BufRead>(
    mut reader: R,
    carried: Option<SessionTagScan>,
) -> (Option<String>, Option<String>, SessionTagScan) {
    let mut state = carried.unwrap_or_default();
    // Tracked apart from `state.tag` so a tag on a half-written line is
    // reported now but not cached: the line is re-read next time.
    let mut last_tag = state.tag.clone();
    let mut last_project = state.project.clone();
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(target: crate::logging::targets::CATALOG_SCAN, error = %e, step = "tag_scan_line", "lite-read tag-scan line read failed; ending scan with last seen tag");
                break;
            }
        }
        let complete = line.last() == Some(&b'\n');
        let raw_len = line.len() as u64;
        // `lines()` yields neither terminator, and both are stripped
        // before the prefix test so a CRLF transcript compares the same
        // bytes it always did.
        if complete {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        // Every line is still validated, not only the candidates: a
        // transcript that is not UTF-8 ended the scan before, and where
        // it ends decides which tag wins. Breaking before the line is
        // credited leaves it to be retried rather than skipped for good.
        let text = match std::str::from_utf8(&line) {
            Ok(text) => text,
            Err(e) => {
                tracing::debug!(target: crate::logging::targets::CATALOG_SCAN, error = %e, step = "tag_scan_line", "lite-read tag-scan line read failed; ending scan with last seen tag");
                break;
            }
        };
        if text.starts_with("{\"type\":\"tag\"")
            && let Some(tag) = extract_last_json_string_field(text, "tag")
            && !tag.is_empty()
        {
            last_tag = Some(tag);
            last_project = extract_json_string_field(text, "project");
            if complete {
                state.tag.clone_from(&last_tag);
                state.project.clone_from(&last_project);
            }
        }
        if complete {
            state.scanned_len += raw_len;
        }
    }
    (last_tag, last_project, state)
}

/// Find the first byte offset where `needle` begins in `haystack`.
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Extract the first occurrence of a JSON string field (`"key":"value"`
/// or `"key": "value"`). Scans bytes directly to survive partial tail
/// reads; unescapes via `serde_json` only when the value contains a
/// backslash. Returns `None` when the field is absent or unterminated.
fn extract_json_string_field(text: &str, key: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let compact = format!("\"{key}\":\"");
    let spaced = format!("\"{key}\": \"");
    for pattern in [compact.as_bytes(), spaced.as_bytes()] {
        if let Some(idx) = find_bytes(bytes, pattern) {
            let value_start = idx + pattern.len();
            let mut i = value_start;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    let raw = std::str::from_utf8(&bytes[value_start..i]).ok()?;
                    return Some(unescape_json_string(raw));
                }
                i += 1;
            }
        }
    }
    None
}

/// Like [`extract_json_string_field`] but returns the LAST occurrence.
fn extract_last_json_string_field(text: &str, key: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let compact = format!("\"{key}\":\"");
    let spaced = format!("\"{key}\": \"");
    let mut last: Option<String> = None;
    // Track the byte offset of the winning match: the compact and
    // spaced patterns are scanned separately, so without comparing
    // positions the spaced scan would clobber a later compact match.
    let mut last_pos: Option<usize> = None;
    for pattern in [compact.as_bytes(), spaced.as_bytes()] {
        let mut search_from = 0usize;
        while search_from < bytes.len() {
            let remaining = &bytes[search_from..];
            let Some(rel_idx) = find_bytes(remaining, pattern) else {
                break;
            };
            let idx = search_from + rel_idx;
            let value_start = idx + pattern.len();
            let mut i = value_start;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    if last_pos.is_none_or(|p| idx >= p)
                        && let Ok(raw) = std::str::from_utf8(&bytes[value_start..i])
                    {
                        last = Some(unescape_json_string(raw));
                        last_pos = Some(idx);
                    }
                    break;
                }
                i += 1;
            }
            search_from = i + 1;
        }
    }
    last
}

/// Unescape a JSON string value. No-op when there are no backslashes.
fn unescape_json_string(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_string();
    }
    let wrapped = format!("\"{raw}\"");
    serde_json::from_str::<String>(&wrapped).unwrap_or_else(|_| raw.to_string())
}

/// Extract the first meaningful user prompt from a JSONL head chunk.
/// Skips `tool_result`, `isMeta`, `isCompactSummary`, slash-command
/// messages (with command-name fallback), and the fixed-prefix skip
/// patterns the CLI's `_SKIP_FIRST_PROMPT_PATTERN` matches. Truncates to
/// 200 chars with an ellipsis.
fn extract_first_prompt_from_head(head: &str) -> Option<String> {
    let mut command_fallback: Option<String> = None;
    for line in head.split('\n') {
        if !line.contains("\"type\":\"user\"") && !line.contains("\"type\": \"user\"") {
            continue;
        }
        if line.contains("\"tool_result\"") {
            continue;
        }
        if line.contains("\"isMeta\":true") || line.contains("\"isMeta\": true") {
            continue;
        }
        if line.contains("\"isCompactSummary\":true") || line.contains("\"isCompactSummary\": true")
        {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry.get("type").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        let Some(content) = message.get("content") else {
            continue;
        };
        let texts: Vec<String> = if let Some(s) = content.as_str() {
            vec![s.to_string()]
        } else if let Some(arr) = content.as_array() {
            arr.iter()
                .filter_map(|b| {
                    (b.get("type").and_then(Value::as_str) == Some("text"))
                        .then(|| b.get("text").and_then(Value::as_str).map(str::to_string))
                        .flatten()
                })
                .collect()
        } else {
            Vec::new()
        };
        for raw in texts {
            let result = raw.replace('\n', " ");
            let result = result.trim();
            if result.is_empty() {
                continue;
            }
            if let Some(cmd) = extract_command_name(result) {
                if command_fallback.is_none() {
                    command_fallback = Some(cmd);
                }
                continue;
            }
            if should_skip_first_prompt(result) {
                continue;
            }
            let truncated = if result.chars().count() > 200 {
                let mut buf: String = result.chars().take(200).collect();
                while buf.ends_with(char::is_whitespace) {
                    buf.pop();
                }
                buf.push('\u{2026}');
                buf
            } else {
                result.to_string()
            };
            return Some(truncated);
        }
    }
    command_fallback
}

/// Extract `<command-name>CMD</command-name>` when present.
pub(crate) fn extract_command_name(s: &str) -> Option<String> {
    const OPEN: &str = "<command-name>";
    const CLOSE: &str = "</command-name>";
    let open = s.find(OPEN)?;
    let after = &s[open + OPEN.len()..];
    let close = after.find(CLOSE)?;
    Some(after[..close].to_string())
}

/// Fixed-prefix counterpart to the CLI's `_SKIP_FIRST_PROMPT_PATTERN`.
pub(crate) fn should_skip_first_prompt(s: &str) -> bool {
    const PREFIXES: [&str; 4] =
        ["<local-command-stdout>", "<session-start-hook>", "<tick>", "<goal>"];
    if PREFIXES.iter().any(|p| s.starts_with(p)) {
        return true;
    }
    if s.starts_with("[Request interrupted by user") && s.contains(']') {
        return true;
    }
    let trimmed = s.trim();
    for (open, close) in
        [("<ide_opened_file>", "</ide_opened_file>"), ("<ide_selection>", "</ide_selection>")]
    {
        if trimmed.starts_with(open) && trimmed.ends_with(close) {
            return true;
        }
    }
    false
}

/// The one transcript at `path`, read for its title and clock.
///
/// A row the catalog mirrored at `Connected` carries a placeholder title
/// until the next scan reads the transcript; this reads that one file for a
/// caller that needs the title now, and `None` when there is no readable
/// transcript there.
///
/// **The tag is not read**, and is `None` on the answer: a tag scan covers
/// the whole file, and a caller that only needs the title must not pay for
/// bytes it does not use.
pub fn read_session_info_at(path: &Path) -> Option<SDKSessionInfo> {
    read_session_info_with(path, None, false)
}

fn read_session_info(path: &Path, cache: Option<&SessionTagCache>) -> Option<SDKSessionInfo> {
    read_session_info_with(path, cache, true)
}

fn read_session_info_with(
    path: &Path,
    cache: Option<&SessionTagCache>,
    scan_tag: bool,
) -> Option<SDKSessionInfo> {
    let session_id = path.file_stem().and_then(|s| s.to_str())?.to_string();
    let lite = read_session_lite(path, cache, scan_tag)?;
    let storage_key = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();
    let mut info = parse_session_info_from_lite(&session_id, &lite, None)?;
    info.storage_key = storage_key;
    Some(info)
}

/// Build an [`SDKSessionInfo`] from a lite head/tail read. Skips
/// sidechain transcripts and metadata-only sessions (no summary
/// after all fallbacks).
fn parse_session_info_from_lite(
    session_id: &str,
    lite: &LiteSessionFile,
    project_path: Option<&str>,
) -> Option<SDKSessionInfo> {
    let head = lite.head.as_str();
    let tail = lite.tail.as_str();

    let first_line = head.find('\n').map_or(head, |idx| &head[..idx]);
    if first_line.contains("\"isSidechain\":true") || first_line.contains("\"isSidechain\": true") {
        return None;
    }

    let custom_title = extract_last_json_string_field(tail, "customTitle")
        .or_else(|| extract_last_json_string_field(head, "customTitle"))
        .or_else(|| extract_last_json_string_field(tail, "aiTitle"))
        .or_else(|| extract_last_json_string_field(head, "aiTitle"));
    let first_prompt = extract_first_prompt_from_head(head);
    // Bias toward labels that identify what the session is about, not
    // what was last said in it. customTitle / aiTitle (claude-written
    // 4-6 word title) is best; first_prompt (the user's opening
    // prompt) is the next-best identifier; lastPrompt (a mid-session
    // follow-up that needs context to interpret) is the fallback
    // because it produces unreadable labels at narrow widths.
    let summary = custom_title
        .clone()
        .or_else(|| first_prompt.clone())
        .or_else(|| extract_last_json_string_field(tail, "lastPrompt"))
        .or_else(|| extract_last_json_string_field(tail, "summary"))?;

    let git_branch = extract_last_json_string_field(tail, "gitBranch")
        .or_else(|| extract_json_string_field(head, "gitBranch"));
    let cwd = extract_json_string_field(head, "cwd").or_else(|| project_path.map(str::to_string));
    // Tag is pre-extracted by `read_session_lite` via a full-file
    // line-scan; neither head nor tail alone covers every position
    // a `{"type":"tag"}` row can land at.
    let tag = lite.tag.clone();
    let created_at = extract_json_string_field(first_line, "timestamp")
        .and_then(|ts| parse_rfc3339_ms(&ts).ok());

    Some(SDKSessionInfo {
        session_id: session_id.to_string(),
        summary,
        last_modified: lite.mtime,
        file_size: Some(lite.size),
        custom_title,
        first_prompt,
        git_branch,
        cwd,
        storage_key: String::new(),
        tag,
        created_at,
    })
}

/// Parse the CLI's RFC-3339 timestamp (e.g. `2026-04-22T04:15:27.123Z`)
/// into Unix epoch milliseconds. Sub-millisecond precision is truncated.
pub(crate) fn parse_rfc3339_ms(ts: &str) -> Result<u64, time::error::Parse> {
    let dt = time::OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339)?;
    let nanos = dt.unix_timestamp_nanos();
    Ok(u64::try_from(nanos / 1_000_000).unwrap_or(0))
}

#[cfg(test)]
mod tests {

    use super::*;

    /// Buffer tracing output so an emitted record can be read back.
    #[derive(Clone, Default)]
    struct LogCapture(std::sync::Arc<parking_lot::Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn capture_logs(f: impl FnOnce()) -> String {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt().with_writer(capture.clone()).finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = capture.0.lock().clone();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The same capture over DEBUG, for the records that are information
    /// about a session's own work rather than a warning about forge (rule 20).
    fn capture_debug_logs(f: impl FnOnce()) -> String {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(capture.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = capture.0.lock().clone();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// A renamed disk field is the one drift this scan cannot otherwise see:
    /// the count stays right and the row still draws, bare or half-filled. The
    /// live arm warns on the same degradation, so the read path has to as well
    /// or the only trace of it is a row with no count and nothing saying why.
    ///
    /// **The shapes are the same failure and are keyed together**: the outer
    /// key renamed, any one of the three fields inside it renamed - the
    /// pre-count's is the one the primitives test calls plausible, and the
    /// trigger's and the post-count's are the symmetric cases - and no metadata
    /// at all. Each names what it left out, so the record points at the key
    /// that moved rather than at the row.
    #[test]
    fn a_boundary_row_whose_facts_did_not_survive_is_logged() {
        for (shape, row, missing) in [
            (
                "outer key renamed",
                r#"{"type":"system","subtype":"compact_boundary","uuid":"cb1","session_id":"s1","compactMetadataMoved":{"trigger":"auto","preTokens":41207}}"#,
                "trigger, preTokens, postTokens",
            ),
            (
                "count renamed inside it",
                r#"{"type":"system","subtype":"compact_boundary","uuid":"cb1","session_id":"s1","compactMetadata":{"trigger":"auto","pre_tokens":41207}}"#,
                "preTokens, postTokens",
            ),
            (
                "trigger renamed inside it",
                r#"{"type":"system","subtype":"compact_boundary","uuid":"cb1","session_id":"s1","compactMetadata":{"triggers":"auto","preTokens":41207}}"#,
                "trigger, postTokens",
            ),
            (
                "post count renamed inside it",
                r#"{"type":"system","subtype":"compact_boundary","uuid":"cb1","session_id":"s1","compactMetadata":{"trigger":"auto","preTokens":41207,"post_tokens":1265}}"#,
                "postTokens",
            ),
            (
                "no metadata at all",
                r#"{"type":"system","subtype":"compact_boundary","uuid":"cb1","session_id":"s1"}"#,
                "trigger, preTokens, postTokens",
            ),
        ] {
            let log = capture_logs(|| {
                parse_session_messages(row.as_bytes());
            });

            assert!(log.contains("cb1"), "the record for a {shape} names its row: {log}");
            assert!(log.contains("s1"), "and the session it was read for: {log}");
            assert!(log.contains(missing), "and the fact {shape} left out: {log}");
        }
    }

    /// The negative control: a row carrying its metadata warns about nothing,
    /// so the record above is about the drift and not about every boundary.
    #[test]
    fn a_boundary_row_with_its_metadata_logs_nothing() {
        let log = capture_logs(|| {
            parse_session_messages(
                br#"{"type":"system","subtype":"compact_boundary","uuid":"cb1","session_id":"s1","compactMetadata":{"trigger":"auto","preTokens":41207,"postTokens":1265}}"#
                    .as_slice(),
            );
        });

        assert!(log.is_empty(), "a row the scan can read warns about nothing: {log}");
    }

    #[test]
    fn sanitize_ascii_only_passthrough() {
        assert_eq!(sanitize_path("alphanum123"), "alphanum123");
        assert_eq!(
            sanitize_path("/Users/developer/projects/forge"),
            "-Users-developer-projects-forge"
        );
    }

    #[test]
    fn extract_last_json_string_field_picks_globally_last_across_forms() {
        // The compact form appears LATER than the spaced form; the
        // globally-last value must win regardless of which pattern is
        // scanned first (the bug was the spaced scan clobbering a later
        // compact match).
        let text = r#"{"tag": "early-spaced"} {"tag":"late-compact"}"#;
        assert_eq!(extract_last_json_string_field(text, "tag"), Some("late-compact".to_owned()));
        // Reverse: spaced later than compact.
        let text2 = r#"{"tag":"early-compact"} {"tag": "late-spaced"}"#;
        assert_eq!(extract_last_json_string_field(text2, "tag"), Some("late-spaced".to_owned()));
    }

    #[test]
    fn simple_hash_matches_known_value() {
        // Reference: _simple_hash("foo") → "26di" (computed from the
        // same 32-bit JS-style hash algorithm).
        assert_eq!(simple_hash("foo"), "26di");
    }

    #[test]
    fn long_path_gets_hash_suffix() {
        let long = "a".repeat(300);
        let got = sanitize_path(&long);
        assert_eq!(got.len(), MAX_SANITIZED_LENGTH + 1 + simple_hash(&long).len());
    }

    #[test]
    fn uuid_validator_accepts_canonical() {
        assert!(is_valid_uuid("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!is_valid_uuid("not-a-uuid"));
        assert!(!is_valid_uuid("550e8400e29b41d4a716446655440000"));
        assert!(!is_valid_uuid(""));
    }

    #[test]
    fn iso_parser_handles_millis() {
        let ms = parse_rfc3339_ms("2026-04-22T00:00:00.500Z").unwrap();
        assert_eq!(ms % 1000, 500);
    }

    #[test]
    fn extract_json_string_field_finds_compact_spaced_and_escaped_values() {
        let cases = [
            (r#"noise {"type":"user","message":{"content":"hi"}} noise"#, "content", "hi"),
            (r#"{"gitBranch": "main"}"#, "gitBranch", "main"),
            (r#"{"customTitle":"he said \"hi\""}"#, "customTitle", r#"he said "hi""#),
        ];
        for (text, field, expected) in cases {
            assert_eq!(
                extract_json_string_field(text, field),
                Some(expected.to_string()),
                "field {field} in {text:?}",
            );
        }
    }

    #[test]
    fn first_prompt_skips_local_command_stdout() {
        let head = r#"{"type":"user","message":{"content":"<local-command-stdout>out</local-command-stdout>"}}
{"type":"user","message":{"content":"actual prompt"}}"#;
        assert_eq!(extract_first_prompt_from_head(head), Some("actual prompt".to_string()));
    }

    #[test]
    fn first_prompt_falls_back_to_command_name() {
        let head = r#"{"type":"user","message":{"content":"<command-name>foo</command-name>"}}"#;
        assert_eq!(extract_first_prompt_from_head(head), Some("foo".to_string()));
    }

    #[test]
    fn first_prompt_skips_tool_result_line() {
        let head = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"x"}]}}
{"type":"user","message":{"content":"real prompt"}}"#;
        assert_eq!(extract_first_prompt_from_head(head), Some("real prompt".to_string()));
    }

    #[test]
    fn parse_session_info_skips_sidechain() {
        let head = "{\"isSidechain\":true,\"type\":\"user\"}\n".to_string();
        let lite = LiteSessionFile { mtime: 0, size: 1, head: head.clone(), tail: head, tag: None };
        assert!(parse_session_info_from_lite("abc", &lite, None).is_none());
    }

    #[test]
    fn parse_session_info_skips_metadata_only() {
        let content = "{\"type\":\"tag\",\"tag\":\"meta\"}\n".to_string();
        let lite = LiteSessionFile {
            mtime: 10,
            size: content.len() as u64,
            head: content.clone(),
            tail: content,
            tag: Some("meta".to_string()),
        };
        // No custom_title, no aiTitle, no lastPrompt, no summary,
        // no first_prompt → skipped.
        assert!(parse_session_info_from_lite("abc", &lite, None).is_none());
    }

    #[test]
    fn parse_session_info_extracts_prompt_and_tag() {
        let content = r#"{"type":"user","timestamp":"2026-04-22T00:00:00.000Z","gitBranch":"main","cwd":"/p","message":{"content":"hello"}}
{"type":"tag","tag":"mytag"}
"#
        .to_string();
        let lite = LiteSessionFile {
            mtime: 99,
            size: content.len() as u64,
            head: content.clone(),
            tail: content,
            tag: Some("mytag".to_string()),
        };
        let info = parse_session_info_from_lite("abc", &lite, None).expect("some");
        assert_eq!(info.first_prompt.as_deref(), Some("hello"));
        assert_eq!(info.summary, "hello");
        assert_eq!(info.tag.as_deref(), Some("mytag"));
        assert_eq!(info.git_branch.as_deref(), Some("main"));
        assert_eq!(info.cwd.as_deref(), Some("/p"));
        assert!(info.created_at.is_some());
    }

    #[test]
    fn find_session_tag_ignores_tag_on_tool_use_lines() {
        // A git-tag tool_use shouldn't be picked up as a session tag -
        // the `"tag"` string appears but the line isn't `{"type":"tag"`.
        let content = r#"{"type":"user","message":{"content":"hi"}}
{"type":"assistant","message":{"content":[{"type":"tool_use","input":{"command":"git tag","tag":"v1.0"}}]}}
"#;
        assert_eq!(scan_tag_from(std::io::Cursor::new(content), None).0, None);
    }

    #[test]
    fn parse_session_info_prefers_custom_title_over_last_prompt() {
        let content = r#"{"type":"user","message":{"content":"initial"}}
{"customTitle":"Curated","lastPrompt":"last"}
"#
        .to_string();
        let lite = LiteSessionFile {
            mtime: 0,
            size: content.len() as u64,
            head: content.clone(),
            tail: content,
            tag: None,
        };
        let info = parse_session_info_from_lite("abc", &lite, None).expect("some");
        assert_eq!(info.summary, "Curated");
        assert_eq!(info.custom_title.as_deref(), Some("Curated"));
    }

    /// **A queued prompt's row sits where the CLI took it, not where it was
    /// enqueued.** The attachment is written at the press, inside the turn it
    /// interrupted; the `queue-operation remove` row is written when the CLI
    /// took the prompt. The live path draws the row at that start, so a read
    /// that served the attachment's position put the words above work written
    /// after the press (rule 25). An attachment with no remove never started
    /// and draws nothing, exactly as the live path drew nothing.
    #[test]
    fn parse_session_messages_places_a_queued_prompt_at_its_start() {
        // claude persists mid-turn queued inputs as
        // `{"type":"attachment", "attachment":{"type":"queued_command",
        // "prompt":"...", "commandMode":"prompt"}}`, and the start as a
        // `queue-operation remove` naming the same words.
        let jsonl = r#"{"type":"user","message":{"role":"user","content":"plain prompt"},"uuid":"u1","session_id":"s1","timestamp":"2026-11-03T12:00:50.000Z"}
{"type":"attachment","attachment":{"type":"queued_command","prompt":"queued prompt","commandMode":"prompt","source_uuid":"p1"},"uuid":"a1","session_id":"s1","timestamp":"2026-11-03T12:00:58.000Z"}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"after the press"}]},"uuid":"as1","session_id":"s1","timestamp":"2026-11-03T12:00:59.000Z"}
{"type":"queue-operation","operation":"remove","timestamp":"2026-11-03T12:01:10.000Z","sessionId":"s1","content":"queued prompt"}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"the answer"}]},"uuid":"as2","session_id":"s1","timestamp":"2026-11-03T12:01:11.000Z"}
{"type":"attachment","attachment":{"type":"queued_command","prompt":"never started","commandMode":"prompt"},"uuid":"a2","session_id":"s1","timestamp":"2026-11-03T12:02:00.000Z"}
"#;
        let msgs = parse_session_messages(jsonl.as_bytes()).messages;
        assert_eq!(msgs.len(), 4, "the prompt that never started draws no row");
        assert_eq!(msgs[0].uuid, "u1");
        assert_eq!(msgs[1].uuid, "as1");
        assert_eq!(msgs[3].uuid, "as2");
        assert!(
            msgs[2].uuid.starts_with("queue-remove-2026-11-03T12:01:10.000Z-"),
            "the row is named by the start it was served at: {:?}",
            msgs[2].uuid,
        );
        let content = msgs[2]
            .message
            .get("content")
            .and_then(Value::as_array)
            .expect("synthesised message has content array");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0].get("type").and_then(Value::as_str), Some("queued_command"));
        assert_eq!(content[0].get("prompt").and_then(Value::as_str), Some("queued prompt"));
        assert_eq!(content[0].get("commandMode").and_then(Value::as_str), Some("prompt"));
        assert_eq!(
            content[0].get("source_uuid").and_then(Value::as_str),
            Some("p1"),
            "the prompt id the live row pairs with",
        );
        assert_eq!(
            msgs[2].timestamp.as_deref(),
            Some("2026-11-03T12:01:10.000Z"),
            "the start's clock, which is where the row is placed",
        );
    }

    /// **A hook run the file persisted is a row the live chat drew.** The live
    /// stream sends each run as a `system/hook_response` frame; the transcript
    /// keeps it as an attachment. Dropping the row left a server page with
    /// none of the SessionStart rows the reader was looking at (rule 25), and
    /// every landing that merged against such a page moved the live rows it
    /// did not carry.
    ///
    /// **The served set is the live stream's, not the file's.** The CLI gates
    /// live hook frames on SessionStart and Setup, so only those events are
    /// served; `hook_additional_context` is aggregate context, not a run, and
    /// the live path drew it as no row at all.
    #[test]
    fn parse_session_messages_serves_the_hook_runs_the_live_wire_forwards() {
        let jsonl = r###"{"type":"attachment","attachment":{"type":"hook_success","hookName":"SessionStart:startup","hookEvent":"SessionStart","content":"## The PR review gate","stdout":"## The PR review gate","exitCode":0,"toolUseID":"tool-1"},"uuid":"h1","sessionId":"s1"}
{"type":"attachment","attachment":{"type":"hook_success","hookName":"PreToolUse:Skill","hookEvent":"PreToolUse","content":"not served live","stdout":"not served live","exitCode":0,"toolUseID":"tool-1"},"uuid":"h-skip","sessionId":"s1"}
{"type":"attachment","attachment":{"type":"hook_additional_context","content":["aggregate context"],"hookName":"SessionStart:startup","hookEvent":"SessionStart","toolUseID":"tool-1"},"uuid":"h-context","sessionId":"s1"}
{"type":"assistant","message":{"id":"m1","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"after the first run"}]},"uuid":"a1","sessionId":"s1"}
{"type":"attachment","attachment":{"type":"hook_success","hookName":"Setup:init","hookEvent":"Setup","content":["line one","line two"],"stdout":"line one\nline two","exitCode":0,"toolUseID":"tool-1"},"uuid":"h2","sessionId":"s1"}
{"type":"attachment","attachment":{"type":"hook_non_blocking_error","hookName":"SessionStart:startup","hookEvent":"SessionStart","stdout":"","stderr":"Failed with non-blocking status code","exitCode":141,"command":"bash til.sh","durationMs":45,"toolUseID":"tool-1"},"uuid":"h3","sessionId":"s1"}
{"type":"attachment","attachment":{"type":"hook_cancelled","hookName":"SessionStart:startup","hookEvent":"SessionStart","command":"check.sh","durationMs":3018,"timedOut":true,"timeoutMs":3000,"toolUseID":"tool-1"},"uuid":"h4","sessionId":"s1"}
{"type":"attachment","attachment":{"type":"hook_success","hookName":"SessionStart:startup","hookEvent":"SessionStart","content":"","stdout":"plugin lines","stderr":"","exitCode":0,"toolUseID":"tool-1"},"uuid":"h5","sessionId":"s1"}
"###;
        let msgs = parse_session_messages(jsonl.as_bytes()).messages;
        assert_eq!(
            msgs.iter().map(|m| m.uuid.clone()).collect::<Vec<_>>().join(","),
            "h1,a1,h2,h3,h4,h5",
            "the served runs, in file order, with the assistant row between them"
        );
        assert!(
            msgs.iter().filter(|m| !matches!(m.kind, SessionMessageKind::System)).count() == 1,
            "a hook row is a system frame, the shape the live path draws"
        );

        let h1 = &msgs[0].message;
        assert_eq!(h1.get("subtype").and_then(Value::as_str), Some("hook_response"));
        assert_eq!(h1.get("hook_id").and_then(Value::as_str), Some("h1"));
        assert_eq!(h1.get("uuid").and_then(Value::as_str), Some("h1"));
        assert_eq!(h1.get("hook_name").and_then(Value::as_str), Some("SessionStart:startup"));
        assert_eq!(h1.get("hook_event").and_then(Value::as_str), Some("SessionStart"));
        assert_eq!(h1.get("output").and_then(Value::as_str), Some("## The PR review gate"));
        assert_eq!(h1.get("stdout").and_then(Value::as_str), Some("## The PR review gate"));
        assert_eq!(h1.get("exit_code").and_then(Value::as_i64), Some(0));
        assert_eq!(h1.get("outcome").and_then(Value::as_str), Some("success"));
        assert_eq!(h1.get("session_id").and_then(Value::as_str), Some("s1"));
        assert_eq!(h1.get("transcript").and_then(Value::as_bool), Some(true));

        let h2 = &msgs[2].message;
        assert_eq!(
            h2.get("output").and_then(Value::as_str),
            Some("line one\nline two"),
            "the content array joins its lines"
        );
        assert_eq!(h2.get("hook_event").and_then(Value::as_str), Some("Setup"));

        let h3 = &msgs[3].message;
        assert_eq!(h3.get("outcome").and_then(Value::as_str), Some("error"));
        assert_eq!(
            h3.get("output").and_then(Value::as_str),
            Some("Failed with non-blocking status code"),
            "the stderr fallback when the combined output and stdout are empty"
        );
        assert_eq!(h3.get("exit_code").and_then(Value::as_i64), Some(141));

        let h4 = &msgs[4].message;
        assert_eq!(h4.get("outcome").and_then(Value::as_str), Some("cancelled"));
        assert_eq!(h4.get("output").and_then(Value::as_str), Some(""));

        let h5 = &msgs[5].message;
        assert_eq!(
            h5.get("output").and_then(Value::as_str),
            Some("plugin lines"),
            "the stdout fallback for a row with no combined content"
        );

        // And the rows still decode as the frames a page serves: the scan's
        // shape is only a carrier, the wire shape is what crosses.
        let frames = messages_from_rows(parse_session_messages(jsonl.as_bytes()).messages, "s1");
        assert!(
            matches!(&frames[0], forge_primitives::Message::HookResponse { output, exit_code, .. }
                if output == "## The PR review gate" && *exit_code == Some(0)),
            "the row decodes to the typed live response"
        );
        assert!(
            matches!(&frames[1], forge_primitives::Message::Assistant { .. }),
            "and the assistant row keeps its place between the hook rows"
        );
        assert!(
            frames.iter().any(|frame| matches!(frame,
                forge_primitives::Message::HookResponse { hook_id, outcome, .. }
                    if hook_id == "h4" && outcome == "cancelled")),
            "and a cancelled run decodes as the same typed response, not the generic system shape"
        );
        let crossed = serde_json::to_value(&frames[0]).expect("the frame crosses");
        for (field, want) in [
            ("hook_id", "h1"),
            ("output", "## The PR review gate"),
            ("outcome", "success"),
            ("transcript", "true"),
        ] {
            assert_eq!(
                crossed.get(field).map(|held| held.to_string().trim_matches('"').to_owned()),
                Some(want.to_owned()),
                "{field} survives the decode"
            );
        }
    }

    /// The count has to come out of the same streamed pass that builds
    /// the messages. A transcript that has compacted is usually a large
    /// one (a session compacts because it is huge), so a second read of
    /// the file to count them would land squarely on the resume path for
    /// exactly the sessions this number is about.
    ///
    /// **And the row rides the list, not only the count.** A resumed
    /// conversation draws its boundaries the way a live one does, which needs
    /// the frame the fold reads: the count alone leaves a page saying
    /// "3 compactions" over a conversation with no boundary anywhere in it.
    #[test]
    fn parse_session_messages_counts_compaction_boundaries() {
        let jsonl = r#"{"type":"user","message":{"role":"user","content":"one"},"uuid":"u1","session_id":"s1"}
{"type":"system","subtype":"compact_boundary","uuid":"cb1","session_id":"s1","compactMetadata":{"trigger":"auto","preTokens":1002459,"postTokens":31253}}
{"type":"assistant","message":{"role":"assistant","content":[]},"uuid":"as1","session_id":"s1"}
{"type":"system","subtype":"compact_boundary","uuid":"cb2","session_id":"s1","compactMetadata":{"trigger":"manual","preTokens":53903,"postTokens":9149}}
{"type":"system","subtype":"init","uuid":"x1","session_id":"s1"}
"#;
        let history = parse_session_messages(jsonl.as_bytes());
        assert_eq!(
            history.compaction_count, 2,
            "both boundaries counted, the other system row not"
        );
        assert_eq!(
            history.messages.len(),
            4,
            "both boundary rows ride the message list, and the unread system row does not"
        );

        // The disk row spells its metadata the CLI's way (`compactMetadata`,
        // `preTokens`) and the decoder keys on the wire's snake_case nesting,
        // so a row handed on un-normalised falls to the generic bucket and
        // draws bare where a live boundary draws its counts.
        let boundary = history
            .messages
            .iter()
            .find(|message| message.uuid == "cb1")
            .expect("the first boundary is carried");
        assert_eq!(boundary.session_id, "s1");
        assert_eq!(
            boundary.message.get("compact_metadata"),
            Some(&serde_json::json!({
                "trigger": "auto",
                "pre_tokens": 1_002_459,
                "post_tokens": 31_253,
            })),
            "normalised to the shape the wire sends",
        );
        assert_eq!(
            serde_json::from_value::<forge_primitives::Message>(boundary.message.clone())
                .expect("the kept row decodes"),
            forge_primitives::Message::CompactBoundary {
                trigger: "auto".to_owned(),
                pre_tokens: 1_002_459,
                post_tokens: Some(31_253),
                uuid: "cb1".to_owned(),
                session_id: "s1".to_owned(),
                metadata_extras: forge_primitives::messages::Extras::new(),
                extras: forge_primitives::messages::Extras::new(),
            },
            "and decodes typed, which is what the fold reads",
        );
    }

    #[test]
    fn parse_session_messages_counts_no_boundaries_in_a_never_compacted_session() {
        let jsonl = r#"{"type":"user","message":{"role":"user","content":"one"},"uuid":"u1","session_id":"s1"}
"#;
        assert_eq!(parse_session_messages(jsonl.as_bytes()).compaction_count, 0);
    }

    /// A turn's hooks are durable only as a `system/stop_hook_summary` row,
    /// and the scan dropped every `system` row that was not a compaction
    /// boundary, so a view opening the page fresh had nothing to draw the
    /// hook row from. The row is carried in the shape the wire sends, so the
    /// same decoder turns it into the frame the fold reads.
    #[test]
    fn parse_session_messages_keeps_a_stop_hook_summary() {
        let jsonl = r#"{"type":"user","message":{"role":"user","content":"one"},"uuid":"u1","session_id":"s1"}
{"type":"system","subtype":"stop_hook_summary","hookCount":2,"hookInfos":[{"command":"just fmt","durationMs":1400},{"command":"just check","durationMs":62000}],"hookErrors":[],"hasOutput":true,"level":"suggestion","preventedContinuation":false,"stopReason":"","toolUseID":"toolu_hook","timestamp":"2026-09-04T00:57:38.264Z","uuid":"h1","sessionId":"s1","cwd":"/proj"}
{"type":"system","subtype":"init","uuid":"x1","session_id":"s1"}
"#;
        let history = parse_session_messages(jsonl.as_bytes());

        assert_eq!(history.messages.len(), 2, "the hook row joins the turn, and nothing else does");
        assert!(
            matches!(history.messages[1].kind, SessionMessageKind::System),
            "kept as the system row it is",
        );
        assert_eq!(
            history.messages[1].uuid, "h1",
            "under its own id, which is what a view keys on"
        );
        assert_eq!(history.messages[1].timestamp.as_deref(), Some("2026-09-04T00:57:38.264Z"));

        let frame: forge_primitives::Message =
            serde_json::from_value(history.messages[1].message.clone())
                .expect("the kept row decodes as the frame the wire sends");
        let forge_primitives::Message::StopHookSummary { actions, hook_infos, .. } = frame else {
            panic!("a hook summary");
        };
        assert_eq!(actions, 2, "carrying the count the row reports");
        assert_eq!(hook_infos.len(), 2, "and one entry per hook behind it");
        assert_eq!(hook_infos[0].command, "just fmt", "each naming what it ran");
        assert_eq!(hook_infos[1].duration_ms, Some(62000), "and how long it took");
    }

    /// **The read serves the frames the live conversation draws.** A
    /// permission refusal, an API error, an informational line and a
    /// notification are rows the CLI persists, and the scan kept no system
    /// row but its two - so a resumed seat or a reopened page lost lines the
    /// live view had. A top-level type this build has no variant for arrives
    /// as itself, exactly as the live decoder surfaces it, while the
    /// transcript's own bookkeeping rows still stay out of the conversation.
    #[test]
    fn parse_session_messages_keeps_the_system_rows_the_live_view_draws() {
        let jsonl = r#"{"type":"system","subtype":"permission_denied","tool_name":"Bash","tool_use_id":"toolu_1","decision_reason_type":"other","decision_reason":"Contains simple_expansion","message":"Contains simple_expansion","uuid":"p1","sessionId":"s1","timestamp":"2026-10-26T10:00:00.000Z"}
{"type":"system","subtype":"api_error","level":"error","error":{"message":"502 upstream request failed","status":502},"retryInMs":610,"uuid":"e1","sessionId":"s1","timestamp":"2026-10-26T10:00:01.000Z"}
{"type":"system","subtype":"informational","content":"Goal cleared","level":"warning","uuid":"i1","sessionId":"s1","timestamp":"2026-10-26T10:00:02.000Z"}
{"type":"system","subtype":"notification","text":"a stop hook errored","priority":"immediate","uuid":"n1","sessionId":"s1","timestamp":"2026-10-26T10:00:03.000Z"}
{"type":"widget_state","widget":{"name":"counter"},"uuid":"w1","sessionId":"s1","timestamp":"2026-10-26T10:00:04.000Z"}
{"type":"worktree-state","worktree":{},"uuid":"ws1"}
{"type":"mode","mode":"default","uuid":"m1"}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-11-03T12:00:58.593Z","sessionId":"s1","content":"a prompt the reader cancelled"}
{"type":"system","subtype":"turn_duration","durationMs":10,"uuid":"t1","sessionId":"s1"}
"#;
        let history = parse_session_messages(jsonl.as_bytes());
        assert_eq!(
            history.messages.iter().map(|row| row.uuid.as_str()).collect::<Vec<_>>(),
            // `t1` is a subtype with no face of its own yet: the client draws
            // it provisionally, so the read keeps it too.
            ["p1", "e1", "i1", "n1", "w1", "t1"],
            "the live rows are kept, and no bookkeeping row is",
        );
        assert!(
            !history.messages.iter().any(|row| {
                row.message.get("type").and_then(serde_json::Value::as_str)
                    == Some("queue-operation")
            }),
            "an enqueue-only queue-operation row is bookkeeping, so a cold read never serves it",
        );

        let messages = messages_from_rows(history.messages, "s1");
        assert!(
            matches!(
                &messages[0],
                forge_primitives::Message::PermissionDenied { tool_use_id, session_id, .. }
                    if tool_use_id == "toolu_1" && session_id == "s1"
            ),
            "the refusal decodes typed, under the session the caller names: {:?}",
            messages[0],
        );
        assert!(
            matches!(
                &messages[1],
                forge_primitives::Message::System { subtype, .. } if subtype == "api_error"
            ),
            "the api error decodes as the generic system frame: {:?}",
            messages[1],
        );
        assert!(
            matches!(
                &messages[2],
                forge_primitives::Message::System { subtype, .. } if subtype == "informational"
            ),
            "and so does the informational line: {:?}",
            messages[2],
        );
        assert!(
            matches!(
                &messages[3],
                forge_primitives::Message::Notification { text, .. }
                    if text == "a stop hook errored"
            ),
            "the notification decodes typed: {:?}",
            messages[3],
        );
        assert!(
            matches!(
                &messages[4],
                forge_primitives::Message::Unknown { type_str, raw }
                    if type_str == "widget_state" && raw["widget"]["name"] == "counter"
            ),
            "an unknown top-level row arrives as itself, payload and all: {:?}",
            messages[4],
        );
        assert!(
            matches!(&messages[5], forge_primitives::Message::TurnDuration { ms: 10, .. }),
            "a system subtype with no face of its own still round-trips: {:?}",
            messages[5],
        );

        let frame = |line: &str| -> forge_primitives::Message {
            serde_json::from_value(serde_json::from_str(line).expect("json"))
                .expect("a decodable frame")
        };
        for served in [
            r#"{"type":"system","subtype":"permission_denied","tool_name":"Bash","tool_use_id":"t","decision_reason_type":"other","decision_reason":"r","message":"r","uuid":"p","session_id":"s"}"#,
            r#"{"type":"system","subtype":"api_error","error":{"message":"down"},"uuid":"e","session_id":"s"}"#,
            r#"{"type":"system","subtype":"informational","content":"c","uuid":"i","session_id":"s"}"#,
            r#"{"type":"system","subtype":"notification","text":"t","uuid":"n","session_id":"s"}"#,
            // A typed system subtype the read keeps while another surface
            // draws it: the numbering has to count its row as the scan does.
            r#"{"type":"system","subtype":"task_progress","task_id":"t","description":"mapping","usage":{"total_tokens":1,"tool_uses":1,"duration_ms":1},"uuid":"tp","session_id":"s"}"#,
        ] {
            assert!(
                has_a_transcript_row(&frame(served)),
                "a frame the read serves counts as having a row: {served}",
            );
        }
        assert!(
            !has_a_transcript_row(&frame(
                r#"{"type":"system","subtype":"init","uuid":"t","session_id":"s"}"#,
            )),
            "a system subtype the read drops still counts as no row",
        );
        assert!(
            !has_a_transcript_row(&frame(
                r#"{"type":"system","subtype":"thinking_tokens","estimated_tokens":100,"estimated_tokens_delta":10,"uuid":"k","session_id":"s"}"#,
            )),
            "the thinking counter is a report figure, not a row",
        );
        assert!(
            has_a_transcript_row(&frame(
                r#"{"type":"system","subtype":"turn_duration","durationMs":1,"uuid":"t","session_id":"s"}"#,
            )),
            "and a subtype the client draws provisionally has its row",
        );
    }

    /// **One spelling of the session in a read frame.** The CLI writes
    /// `sessionId` on a row and the wire sends `session_id`; a kept row that
    /// carried both named the session twice, which is what a reader expanding
    /// a provisional row saw raw (the maintainer, 2026-10-28). The scan drops the row's
    /// own spelling, so the read frame is shaped like the live one.
    #[test]
    fn a_kept_system_row_carries_one_session_spelling() {
        let jsonl = r#"{"type":"system","subtype":"api_error","error":{"message":"down"},"uuid":"e1","sessionId":"s1","timestamp":"2026-10-28T10:00:00.000Z"}
{"type":"system","subtype":"stop_hook_summary","hookCount":0,"hookInfos":[],"hookErrors":[],"hasOutput":false,"level":"suggestion","preventedContinuation":false,"stopReason":"","toolUseID":"toolu_h","uuid":"h1","sessionId":"s1","timestamp":"2026-10-28T10:00:01.000Z"}
"#;
        let frames = messages_from_rows(parse_session_messages(jsonl.as_bytes()).messages, "s1");
        assert_eq!(frames.len(), 2, "both kept system rows reach the frame");
        for (at, frame) in frames.iter().enumerate() {
            let wire = serde_json::to_value(frame).expect("a frame serialises").to_string();
            assert!(
                !wire.contains("\"sessionId\""),
                "frame {at} carries the CLI's spelling as well as the wire's: {wire}",
            );
            assert_eq!(
                wire.matches("\"session_id\"").count(),
                1,
                "frame {at} names the session exactly once: {wire}",
            );
        }
    }

    /// **One list, two consumers.** The scan and the client filter the same
    /// `system` subtypes: a subtype in one and not the other either loses a
    /// row at the transcript or draws one live that a reopened conversation
    /// cannot serve. The two live in different languages, so this test reads
    /// the client's literal and compares it with this crate's const.
    #[test]
    fn the_system_skip_list_matches_the_clients() {
        const CLIENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../client/src/chat/units.ts");
        const MARKER: &str = "const SYSTEM_DRAWN_ELSEWHERE: ReadonlySet<string> = new Set([";
        let source = std::fs::read_to_string(CLIENT)
            .unwrap_or_else(|err| panic!("the client's fold is readable at {CLIENT}: {err}"));
        let start =
            source.find(MARKER).unwrap_or_else(|| panic!("the client still declares {MARKER:?}"));
        let block = &source[start + MARKER.len()..];
        let end = block
            .find("]);")
            .unwrap_or_else(|| panic!("the client's skip list closes after its entries"));
        let mut theirs: Vec<String> = block[..end]
            .split(',')
            .filter_map(|entry| {
                let entry = entry.trim();
                let quoted = entry.strip_prefix('\'')?.strip_suffix('\'')?;
                (!quoted.is_empty()).then(|| quoted.to_owned())
            })
            .collect();
        assert!(
            !theirs.is_empty(),
            "the client's skip list parsed to nothing, so this test compared nothing",
        );
        theirs.sort();
        // **One entry is the two lists' deliberate split, and both sides
        // state it.** The scan keeps `task_notification` because a transcript
        // never holds the frame; the client must not, because it draws that
        // frame live - the wire is the completion's only live carrier, and a
        // client list that named it would silence the notice. Every other
        // entry stays in step, and any new difference is drift.
        let split = "task_notification";
        assert!(
            SYSTEM_ROWS_DRAWN_ELSEWHERE.contains(&split),
            "the scan keeps the live-only completion frame off a transcript read",
        );
        assert!(
            !theirs.iter().any(|entry| entry == split),
            "and the client draws it, so its skip list must not name it: {theirs:?}",
        );
        let mut ours: Vec<String> = SYSTEM_ROWS_DRAWN_ELSEWHERE
            .iter()
            .filter(|name| **name != split)
            .map(|name| (*name).to_owned())
            .collect();
        ours.sort();
        assert_eq!(
            ours, theirs,
            "the scan's SYSTEM_ROWS_DRAWN_ELSEWHERE and the client's SYSTEM_DRAWN_ELSEWHERE \
             have diverged beyond the one carrier split; a subtype belongs in both or neither",
        );
    }

    /// **Every row a transcript read keeps reaches the wire stamped**, which
    /// is what a page's clock is read from: an open page anchors a turn on
    /// the first row that carries a stamp, and the row that opens a turn is
    /// the reader's own - so a kind that loses its stamp is a turn that draws
    /// with no age at all until an assistant frame lands.
    #[test]
    fn every_row_a_transcript_read_keeps_reaches_the_wire_stamped() {
        let jsonl = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]},"uuid":"u1","sessionId":"s1","timestamp":"2026-10-15T05:18:05.217Z"}
{"type":"attachment","attachment":{"type":"queued_command","prompt":"queued words","commandMode":"prompt"},"uuid":"a1","session_id":"s1","timestamp":"2026-10-15T05:19:00.100Z"}
{"type":"queue-operation","operation":"remove","timestamp":"2026-10-15T05:19:03.000Z","sessionId":"s1","content":"queued words"}
{"type":"assistant","message":{"id":"m1","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"working"}]},"uuid":"a1","sessionId":"s1","timestamp":"2026-10-15T05:19:05.544Z"}
{"type":"system","subtype":"stop_hook_summary","hookCount":1,"hookInfos":[],"hookErrors":[],"hasOutput":false,"level":"suggestion","preventedContinuation":false,"stopReason":"","toolUseID":"tu1","uuid":"h1","sessionId":"s1","timestamp":"2026-10-15T05:19:40.632Z"}
{"type":"system","subtype":"compact_boundary","uuid":"b1","sessionId":"s1","compactMetadata":{"trigger":"auto","preTokens":1018466,"postTokens":19526},"timestamp":"2026-10-15T05:20:11.004Z"}
"#;
        let history = parse_session_messages(jsonl.as_bytes());
        let messages = messages_from_rows(history.messages, "s1");

        let stamps: Vec<(String, Option<String>)> = messages
            .iter()
            .map(|message| {
                let value = serde_json::to_value(message).expect("encode");
                let kind = value["type"].as_str().unwrap_or("?").to_owned();
                (kind, value["timestamp"].as_str().map(str::to_owned))
            })
            .collect();
        assert_eq!(
            stamps,
            vec![
                ("user".to_owned(), Some("2026-10-15T05:18:05.217Z".to_owned())),
                ("user".to_owned(), Some("2026-10-15T05:19:03.000Z".to_owned())),
                ("assistant".to_owned(), Some("2026-10-15T05:19:05.544Z".to_owned())),
                ("system".to_owned(), Some("2026-10-15T05:19:40.632Z".to_owned())),
                ("system".to_owned(), Some("2026-10-15T05:20:11.004Z".to_owned())),
            ],
            "each kept kind must carry the row's own stamp, in the row's own order",
        );
    }

    #[test]
    fn parse_session_messages_skips_attachment_without_queued_command() {
        // Other attachment subtypes (image, document, etc.) are not
        // user-bubble-worthy - keep skipping them.
        let jsonl = r#"{"type":"attachment","attachment":{"type":"image","source":{}},"uuid":"a1","session_id":"s1"}
{"type":"assistant","message":{"role":"assistant","content":[]},"uuid":"as1","session_id":"s1"}
"#;
        let msgs = parse_session_messages(jsonl.as_bytes()).messages;
        assert_eq!(msgs.len(), 1, "non-queued_command attachment must be skipped");
        assert!(matches!(msgs[0].kind, SessionMessageKind::Assistant));
    }

    /// A transcript can carry a block of records twice: the second copies
    /// share the `uuid`, `type` and message content of the first and differ
    /// only in metadata fields, and they sit right after a later run's
    /// session-state rows. The whole-file read handed both copies on, so a
    /// resumed or freshly-opened conversation drew the block twice. The
    /// `uuid` is the key that absorbs it - unique per record and stable
    /// across the pair.
    #[test]
    fn parse_session_messages_reads_a_duplicated_block_once() {
        let jsonl = r#"{"type":"user","message":{"role":"user","content":"first"},"uuid":"u1","session_id":"s1","timestamp":"2026-09-04T02:23:48.850Z"}
{"type":"assistant","message":{"id":"msg_01","role":"assistant","content":[{"type":"text","text":"answer"}]},"uuid":"a1","session_id":"s1","timestamp":"2026-09-04T02:23:50.062Z"}
{"type":"last-prompt","uuid":"lp1"}
{"type":"tag","tag":"t"}
{"type":"user","message":{"role":"user","content":"first"},"uuid":"u1","slug":"structured-pondering-nygaard","session_id":"s1","timestamp":"2026-09-04T02:23:48.850Z"}
{"type":"assistant","message":{"id":"msg_01","role":"assistant","content":[{"type":"text","text":"answer"}]},"uuid":"a1","slug":"structured-pondering-nygaard","session_id":"s1","timestamp":"2026-09-04T02:23:50.062Z"}
"#;
        let history = parse_session_messages(jsonl.as_bytes());
        assert_eq!(
            history.messages.iter().map(|row| row.uuid.as_str()).collect::<Vec<_>>(),
            ["u1", "a1"],
            "the duplicated block reads once, in its original order, and the session-state rows \
             stay out",
        );
    }

    /// The dedupe keys on `uuid`, so a boundary row counted from a duplicated
    /// block is one compaction, not two: the second copy is the same cut.
    #[test]
    fn parse_session_messages_counts_a_duplicated_boundary_once() {
        let jsonl = r#"{"type":"user","message":{"role":"user","content":"one"},"uuid":"u1","session_id":"s1"}
{"type":"system","subtype":"compact_boundary","uuid":"cb1","session_id":"s1","compactMetadata":{"trigger":"auto","preTokens":1002459,"postTokens":31253}}
{"type":"last-prompt","uuid":"lp1"}
{"type":"system","subtype":"compact_boundary","uuid":"cb1","slug":"s","session_id":"s1","compactMetadata":{"trigger":"auto","preTokens":1002459,"postTokens":31253}}
"#;
        let history = parse_session_messages(jsonl.as_bytes());
        assert_eq!(history.compaction_count, 1, "one boundary, written twice");
        assert_eq!(history.messages.len(), 2, "and drawn once");
    }

    fn session_info_with_tag(session_id: &str, tag: Option<&str>) -> SDKSessionInfo {
        SDKSessionInfo {
            session_id: session_id.to_string(),
            summary: "test".to_string(),
            last_modified: 0,
            file_size: None,
            custom_title: None,
            first_prompt: None,
            git_branch: None,
            cwd: None,
            storage_key: String::new(),
            tag: tag.map(str::to_string),
            created_at: None,
        }
    }

    #[test]
    fn parse_session_info_filter_excludes_thread_tag_by_default() {
        let content = "{\"type\":\"user\",\"timestamp\":\"2026-04-22T00:00:00.000Z\",\"message\":{\"content\":\"hi\"}}\n{\"type\":\"tag\",\"tag\":\"forge:thread:reviewer\"}\n".to_string();
        let lite = LiteSessionFile {
            mtime: 0,
            size: content.len() as u64,
            head: content.clone(),
            tail: content,
            tag: Some("forge:thread:reviewer".to_string()),
        };
        let info = parse_session_info_from_lite("abc", &lite, None).expect("some");
        assert_eq!(info.tag.as_deref(), Some("forge:thread:reviewer"));
        // The session is still parseable - filtering happens at the
        // list_sessions caller layer, not here.
        assert!(should_exclude_thread_tag(&info));
    }

    /// Both seat-tag prefixes are excluded, while an unrelated tag and an
    /// untagged session pass. The pre-cut worker prefix is a seat tag too:
    /// without this a historical thread transcript reappears as the project
    /// seat's own session in its `/resume` list.
    #[test]
    fn should_exclude_thread_tag_recognises_both_seat_prefixes() {
        let cases = [
            ("s1", Some("forge:thread:reviewer"), true),
            ("s1", Some("forge:worker:reviewer"), true),
            ("s1", Some("not-a-seat-tag"), false),
            ("s2", None, false),
        ];
        for (id, tag, expected) in cases {
            let info = session_info_with_tag(id, tag);
            assert_eq!(
                should_exclude_thread_tag(&info),
                expected,
                "tag {tag:?} on {id} must answer {expected}",
            );
        }
    }

    /// A one-row transcript, tagged when `tag` is given.
    fn transcript(tag: Option<&str>) -> String {
        use std::fmt::Write as _;
        let mut body = "{\"type\":\"user\",\"timestamp\":\"2026-04-22T00:00:00.000Z\",\
                        \"message\":{\"content\":\"hi\"}}\n"
            .to_owned();
        if let Some(tag) = tag {
            let _ = writeln!(body, "{{\"type\":\"tag\",\"tag\":\"{tag}\"}}");
        }
        body
    }

    /// The listing's ids, in the order the scan answered them.
    fn session_ids(entries: &[SDKSessionInfo]) -> Vec<String> {
        entries.iter().map(|info| info.session_id.clone()).collect()
    }

    /// The scan's directory for `cwd`, which the listing reads.
    fn dir_for(config: &Path, cwd: &str) -> PathBuf {
        projects_dir_for(config).join(project_key_for_directory(Some(cwd)))
    }

    /// An explicit mtime, so an ordering assertion does not rest on files
    /// written inside the same millisecond.
    fn set_age(path: &Path, seconds: u64) {
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds.max(1));
        fs::File::options()
            .write(true)
            .open(path)
            .expect("open for its mtime")
            .set_modified(when)
            .expect("set its mtime");
    }

    /// A listing is the seat's own sessions. A thread's label is what it
    /// can resume, and the directory cannot answer that alone: a non-git
    /// thread shares the project root with its orchestrator, so the two seats'
    /// transcripts sit in one directory. Catches a filter that hides
    /// every thread tag whatever the seat, one that keeps another label's
    /// sessions, and one that matches a label by prefix - `alpha` must not
    /// offer `alpha-2`'s sessions, which a resume would adopt as its own.
    #[tokio::test]
    async fn a_listing_keeps_the_seats_own_sessions_and_no_others() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("project");
        fs::create_dir_all(&cwd).unwrap();
        let cwd = cwd.to_string_lossy().into_owned();
        let dir = dir_for(tmp.path(), &cwd);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(&dir, "orchestrator-own", &transcript(None));
        write_session_jsonl(&dir, "alpha-own", &transcript(Some("forge:thread:alpha")));
        write_session_jsonl(&dir, "alpha-2-own", &transcript(Some("forge:thread:alpha-2")));
        write_session_jsonl(&dir, "beta-own", &transcript(Some("forge:thread:beta")));
        // A pre-cut transcript still carries the old prefix: it is a seat's
        // history, never the project seat's own resumable session.
        write_session_jsonl(&dir, "alpha-legacy", &transcript(Some("forge:worker:alpha")));

        let orchestrator =
            list_sessions(tmp.path(), Some(&cwd), None, 0, Threads::Hidden, None).await;
        assert_eq!(
            session_ids(&orchestrator),
            vec!["orchestrator-own"],
            "an orchestrator's listing is the project's own sessions, never its threads'"
        );

        let thread =
            list_sessions(tmp.path(), Some(&cwd), None, 0, Threads::Only("alpha".to_owned()), None)
                .await;
        assert_eq!(
            session_ids(&thread),
            vec!["alpha-own"],
            "a thread's listing is the sessions its own label ran, not its prefix kin's, and never a pre-cut transcript's"
        );
    }

    /// **A thread's listing does not read what its cached tags already rule
    /// out** (#2567). The head-and-tail read of every transcript in the
    /// directory was the whole cost of a `/resume` list on a non-git thread,
    /// which shares the project root with its orchestrator. The answer is the same
    /// rows either way, so the skip is read off its own log line.
    #[tokio::test]
    async fn a_threads_listing_skips_what_its_cached_tags_rule_out() {
        let logs = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(logs.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("project");
        fs::create_dir_all(&cwd).unwrap();
        let cwd = cwd.to_string_lossy().into_owned();
        let dir = dir_for(tmp.path(), &cwd);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(&dir, "orchestrator-own", &transcript(None));
        write_session_jsonl(&dir, "beta-own", &transcript(Some("forge:thread:beta")));
        write_session_jsonl(&dir, "alpha-own", &transcript(Some("forge:thread:alpha")));

        // A boot scan's cache: one full pass, then exactly what it learned.
        let first = std::sync::Arc::new(SessionTagCache::new(std::collections::HashMap::new()));
        let read =
            list_sessions(tmp.path(), Some(&cwd), None, 0, Threads::Hidden, Some(&first)).await;
        assert_eq!(read.len(), 1, "precondition: an orchestrator's listing hides its threads");
        let prior: std::collections::HashMap<String, SessionTagScan> =
            first.updates().into_iter().collect();
        assert_eq!(prior.len(), 3, "and the pass still read every transcript's tag");
        let warm = std::sync::Arc::new(SessionTagCache::new(prior));

        let thread = list_sessions(
            tmp.path(),
            Some(&cwd),
            None,
            0,
            Threads::Only("alpha".to_owned()),
            Some(&warm),
        )
        .await;
        assert_eq!(
            session_ids(&thread),
            vec!["alpha-own"],
            "the listing is still the label's own sessions",
        );
        let logged = String::from_utf8(logs.0.lock().clone()).unwrap();
        assert!(
            logged.contains("session_scan_narrowed") && logged.contains("skipped=2"),
            "the two transcripts the cache ruled out are named as skipped: {logged}",
        );

        // **A transcript that grew is read, not skipped.** The bytes since the
        // last scan can carry a `/new` re-tag, so a cache entry behind its
        // file proves nothing - and here the new tag makes the file the
        // thread's own.
        let mut retagged = transcript(Some("forge:thread:beta"));
        retagged.push_str("{\"type\":\"tag\",\"tag\":\"forge:thread:alpha\"}\n");
        write_session_jsonl(&dir, "beta-own", &retagged);
        let again = list_sessions(
            tmp.path(),
            Some(&cwd),
            None,
            0,
            Threads::Only("alpha".to_owned()),
            Some(&warm),
        )
        .await;
        // The scan orders by millisecond mtime, so rows written inside one
        // millisecond have no promised order among themselves.
        let mut again_ids = session_ids(&again);
        again_ids.sort();
        assert_eq!(
            again_ids,
            vec!["alpha-own", "beta-own"],
            "a transcript that changed after its scan must be read, not skipped",
        );

        // **A path the cache has never seen is read, not skipped.** The cache
        // cannot vouch for a transcript created after its scan.
        write_session_jsonl(&dir, "gamma-own", &transcript(Some("forge:thread:alpha")));
        let fresh = list_sessions(
            tmp.path(),
            Some(&cwd),
            None,
            0,
            Threads::Only("alpha".to_owned()),
            Some(&warm),
        )
        .await;
        let fresh_ids = session_ids(&fresh);
        assert!(
            fresh_ids.iter().any(|id| id.as_str() == "gamma-own"),
            "a transcript the cache has not scanned must be read: {fresh_ids:?}",
        );
    }

    /// **The cap bounds the reads, not only the answer** (#2567). A label
    /// with more runs than a page serves must not pay a head-and-tail read
    /// per transcript: the newest are read first and the scan stops when the
    /// answer is full.
    #[tokio::test]
    async fn a_capped_listing_reads_only_the_rows_it_serves() {
        let logs = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(logs.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("project");
        fs::create_dir_all(&cwd).unwrap();
        let cwd = cwd.to_string_lossy().into_owned();
        let dir = dir_for(tmp.path(), &cwd);
        fs::create_dir_all(&dir).unwrap();
        // **Created oldest-first, so directory order and mtime order
        // disagree.** run-7 is written first and run-0 last; a scan that
        // trusts readdir's order answers the oldest rows and the assertion
        // below fails.
        for at in (0..8).rev() {
            let path = write_session_jsonl(
                &dir,
                &format!("run-{at}"),
                &transcript(Some("forge:thread:alpha")),
            );
            // run-0 is the newest, run-7 the oldest.
            set_age(&path, at + 1);
        }

        let listed = list_sessions(
            tmp.path(),
            Some(&cwd),
            Some(2),
            0,
            Threads::Only("alpha".to_owned()),
            None,
        )
        .await;
        assert_eq!(session_ids(&listed), vec!["run-0", "run-1"], "the two newest rows");

        let logged = String::from_utf8(logs.0.lock().clone()).unwrap();
        assert!(
            logged.contains("session_scan_read") && logged.contains("read=2"),
            "the scan read every transcript for a two-row page: {logged}",
        );

        // The control: no cap still reads the whole directory.
        let all =
            list_sessions(tmp.path(), Some(&cwd), None, 0, Threads::Only("alpha".to_owned()), None)
                .await;
        assert_eq!(all.len(), 8, "an uncapped listing reads every transcript");
    }

    /// The thread filter lands BEFORE the cap, so a listing is never
    /// shortened by rows it would not have carried. Catches the cap-first
    /// order: with the newest transcript a thread's, a cap of one spends
    /// its single slot on that row and answers nothing.
    #[tokio::test]
    async fn the_cap_is_applied_to_the_rows_the_listing_carries() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("project");
        fs::create_dir_all(&cwd).unwrap();
        let cwd = cwd.to_string_lossy().into_owned();
        let dir = dir_for(tmp.path(), &cwd);
        fs::create_dir_all(&dir).unwrap();
        let held = write_session_jsonl(&dir, "orchestrator-own", &transcript(None));
        // The thread's row is the newest, so a cap spent before the filter
        // lands on it and the listing comes back empty.
        let newest =
            write_session_jsonl(&dir, "alpha-own", &transcript(Some("forge:thread:alpha")));
        set_age(&held, 600);
        set_age(&newest, 60);

        let capped = list_sessions(tmp.path(), Some(&cwd), Some(1), 0, Threads::Hidden, None).await;
        assert_eq!(
            session_ids(&capped),
            vec!["orchestrator-own"],
            "the cap must be spent on the rows the listing carries"
        );
    }

    // -----------------------------------------------------------------
    // Tag-scan regression tests.
    //
    // The tag row is written ONCE at session start and persists for the
    // life of the JSONL; PR #167's `/new` flow can re-write a tag
    // mid-file. The lite head/tail window misses both cases on large
    // transcripts. These tests exercise the full-file scan path via
    // `read_session_info`.
    // -----------------------------------------------------------------

    fn write_session_jsonl(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(format!("{name}.jsonl"));
        fs::write(&path, body).unwrap();
        path
    }

    /// The tag row is written ONCE at session start or re-written mid-file
    /// (the `/new` flow), and for a large transcript either can land outside
    /// both the head and tail windows. The full-file `read_session_info`
    /// scan still finds it in both positions.
    #[test]
    fn read_session_info_finds_tag_at_start_or_mid_file() {
        // The bug shape: tag row is written at session start and sits
        // permanently near byte 0. Tail-only extraction scans only
        // the last LITE_READ_BUF_SIZE bytes, so for any transcript
        // > ~130 KB the tag falls outside the tail window and resume
        // sees `info.tag = None`. Build a transcript well past two
        // window-widths so the bug is unambiguous. Mid-file, the `/new`
        // case: the CLI appends a fresh tag row at the current cursor,
        // which for a large transcript is neither head nor tail.
        let window = usize::try_from(LITE_READ_BUF_SIZE).unwrap();
        let head_row = "{\"type\":\"user\",\"timestamp\":\"2026-04-22T00:00:00.000Z\",\"message\":{\"content\":\"hello\"}}\n";
        let filler = "{\"type\":\"assistant\",\"message\":{\"content\":\"x\"}}\n";
        let build = |tag: &str, filler_before_tag: usize| {
            use std::fmt::Write as _;
            let mut body = String::from(head_row);
            while body.len() < filler_before_tag {
                body.push_str(filler);
            }
            let _ = writeln!(body, "{{\"type\":\"tag\",\"tag\":\"{tag}\"}}");
            while body.len() < window * 3 {
                body.push_str(filler);
            }
            body
        };

        for (label, tag, filler_before_tag) in [
            ("a tag at the start of a large file", "forge:thread:reviewer", 0),
            ("a tag mid-file after the head window", "forge:thread:tester", window + 4_096),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let path = write_session_jsonl(tmp.path(), "abc", &build(tag, filler_before_tag));

            let info = read_session_info(&path, None).expect("session info parsed");
            assert_eq!(info.tag.as_deref(), Some(tag), "{label}");
        }
    }

    /// **The title read does not scan for the tag.** A tag scan covers the
    /// whole file, and the caller that reads one transcript for its title (a
    /// catalog row mirrored at Connected) must not pay for bytes it does not
    /// use; routing that call back through the full read would restore the
    /// scan, and the tag on the answer is what says so.
    #[test]
    fn a_title_read_carries_the_title_and_not_the_tag() {
        let tmp = tempfile::tempdir().unwrap();
        let tagged = "{\"type\":\"user\",\"message\":{\"content\":\"the work I left\"}}\n\
                      {\"type\":\"tag\",\"tag\":\"forge:thread:gone\"}\n";
        let path = write_session_jsonl(tmp.path(), "abc", tagged);

        let info = read_session_info_at(&path).expect("a readable transcript");

        assert_eq!(info.summary, "the work I left", "the title is read");
        assert_eq!(info.tag, None, "and the tag is not, because that scan is the whole file");
    }

    /// A transcript that shrank was truncated or replaced, so an offset
    /// recorded against the old bytes describes nothing in the new ones.
    /// Resuming past the end of the replacement would read no bytes at
    /// all and keep answering with a tag the file no longer contains.
    #[test]
    fn a_shrunk_transcript_is_scanned_again_rather_than_resumed() {
        let tmp = tempfile::tempdir().unwrap();
        let tagged = "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n\
                      {\"type\":\"tag\",\"tag\":\"forge:thread:gone\"}\n";
        let path = write_session_jsonl(tmp.path(), "abc", tagged);

        let cache = SessionTagCache::default();
        assert_eq!(
            read_session_lite(&path, Some(&cache), true).unwrap().tag.as_deref(),
            Some("forge:thread:gone"),
            "the first scan must find the tag it will later be asked to forget"
        );

        // Replay the cache the store would have handed back, then replace
        // the file with shorter, untagged content.
        let primed = SessionTagCache::new(cache.updates().into_iter().collect());
        std::fs::write(&path, "{\"type\":\"user\",\"message\":{\"content\":\"x\"}}\n").unwrap();

        assert_eq!(
            read_session_lite(&path, Some(&primed), true).unwrap().tag,
            None,
            "a replaced transcript must be re-scanned, not answered from the old offset"
        );
    }

    /// A resumed scan must agree with a whole-file one for every split
    /// point, and the hard case is a split inside a line: the writer had
    /// only flushed half a tag row when the previous scan ran. Crediting
    /// the file's length rather than the last newline would restart in
    /// the middle of that row, fail the prefix test, and lose the tag
    /// for good - it is never re-read.
    #[test]
    fn a_resumed_scan_sees_a_tag_that_was_half_written_when_it_stopped() {
        let settled = "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n";
        let tag_row = "{\"type\":\"tag\",\"tag\":\"forge-thread-x\"}\n";
        // The first scan sees a whole line plus the front of the tag row.
        let torn = &tag_row[..20];
        let (found, _project, state) =
            scan_tag_from(std::io::Cursor::new(format!("{settled}{torn}")), None);
        assert_eq!(found, None, "half a tag row carries no closing quote to parse");
        assert_eq!(
            state.scanned_len,
            settled.len() as u64,
            "an unterminated line must not be credited, or it is skipped on resume"
        );

        // The writer finishes the row; the next scan resumes from the
        // recorded offset, exactly as the production path seeks.
        let whole = format!("{settled}{tag_row}");
        let resume_at = usize::try_from(state.scanned_len).unwrap();
        let (resumed, _project, _) =
            scan_tag_from(std::io::Cursor::new(&whole[resume_at..]), Some(state));
        assert_eq!(
            resumed.as_deref(),
            Some("forge-thread-x"),
            "a resumed scan must find the completed row a whole-file scan would"
        );
        assert_eq!(
            resumed,
            scan_tag_from(std::io::Cursor::new(whole.as_str()), None).0,
            "resuming must agree with scanning the whole file"
        );
    }

    #[test]
    fn read_session_info_picks_last_tag_when_multiple() {
        // Preserve PR #167 semantics: when the JSONL carries multiple
        // tag rows (original spawn tag + later `/new` re-tag), the
        // most recent one wins. File must be larger than two window
        // widths so neither tag lands in head or tail, otherwise the
        // old tail-only path would coincidentally pick the right one
        // and mask a behavioural regression.
        let window = usize::try_from(LITE_READ_BUF_SIZE).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let mut body = String::new();
        body.push_str(
            "{\"type\":\"user\",\"timestamp\":\"2026-04-22T00:00:00.000Z\",\"message\":{\"content\":\"hi\"}}\n",
        );
        body.push_str("{\"type\":\"tag\",\"tag\":\"first\"}\n");
        let filler = "{\"type\":\"assistant\",\"message\":{\"content\":\"x\"}}\n";
        while body.len() < window + 4_096 {
            body.push_str(filler);
        }
        body.push_str("{\"type\":\"tag\",\"tag\":\"second\"}\n");
        while body.len() < window * 3 {
            body.push_str(filler);
        }
        let path = write_session_jsonl(tmp.path(), "abc", &body);

        let info = read_session_info(&path, None).expect("session info parsed");
        assert_eq!(info.tag.as_deref(), Some("second"));
    }

    #[test]
    fn read_session_info_reports_storage_dir_key() {
        // The storage key is the `projects/<KEY>/` dir the transcript
        // physically lives in - ground truth, unlike the head-read cwd.
        let tmp = tempfile::tempdir().unwrap();
        let storage_key = "-Users-me-Projects-playground--claude-worktrees-gpt-tutor";
        let project_dir = tmp.path().join(storage_key);
        fs::create_dir_all(&project_dir).unwrap();
        let path = write_session_jsonl(
            &project_dir,
            "abc",
            "{\"type\":\"user\",\"timestamp\":\"2026-04-22T00:00:00.000Z\",\"message\":{\"content\":\"hi\"}}\n",
        );

        let info = read_session_info(&path, None).expect("session info parsed");
        assert_eq!(
            info.storage_key, storage_key,
            "the scanned session reports the projects/<KEY>/ dir it lives in",
        );
    }

    /// A sub-agent's own frames live only in the CLI's sidecar
    /// (`<session>/subagents/agent-*.jsonl`), which nothing read: after a
    /// resume the dispatch's card held no calls (#1763). The transcript read
    /// folds each sidecar under the first dispatch its chain answers - where
    /// the dispatch ran, not at the end - which is the join the card fold
    /// reads.
    #[test]
    fn get_session_messages_folds_subagent_sidecars_under_their_dispatch() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440000";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(
            &dir,
            session_id,
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_dispatch\",\"name\":\"Agent\",\"input\":{\"prompt\":\"explore\"}}]},\"uuid\":\"a1\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_dispatch\",\"content\":\"done\"}]},\"uuid\":\"u1\"}\n\
             {\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"after\"}]},\"uuid\":\"a2\"}\n",
        );
        // The CLI's own layout: one sidecar per sub-agent, the dispatch it
        // ran under named in the sibling meta file.
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"description\":\"map it\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-abc.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_child\",\"name\":\"Bash\",\"input\":{\"command\":\"ls\"}}]},\"uuid\":\"c1\"}\n\
             {\"type\":\"user\",\"isSidechain\":true,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_child\",\"content\":\"out\"}]},\"uuid\":\"c2\"}\n",
        )
        .unwrap();
        // Two sidecars can share one dispatch, and both join under it.
        fs::write(
            sidecars.join("agent-def.meta.json"),
            "{\"agentType\":\"Explore\",\"description\":\"more\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-def.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"second\"}]},\"uuid\":\"d1\"}\n",
        )
        .unwrap();
        // A sidecar whose dispatch is not in the transcript joins nothing;
        // a meta with no sidecar file is skipped rather than failing the read.
        fs::write(
            sidecars.join("agent-zzz.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_absent\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-zzz.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"orphan\"}]},\"uuid\":\"x1\"}\n",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nofile.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        // A sidecar with no meta at all, a meta that does not parse, and a
        // meta whose dispatch id is empty are each dropped rather than
        // failing the read or joining anything.
        for (stem, frame) in [("agent-lone", "y1"), ("agent-bad", "y2"), ("agent-empty", "y3")] {
            if stem != "agent-lone" {
                let meta = if stem == "agent-bad" {
                    "not json".to_owned()
                } else {
                    "{\"agentType\":\"Explore\",\"toolUseId\":\"\"}".to_owned()
                };
                fs::write(sidecars.join(format!("{stem}.meta.json")), meta).unwrap();
            }
            fs::write(
                sidecars.join(format!("{stem}.jsonl")),
                format!(
                    "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{frame}\"}}]}},\"uuid\":\"{frame}\"}}\n"
                ),
            )
            .unwrap();
        }

        let messages =
            get_session_messages(config_dir.path(), session_id, Some(directory)).messages;

        let uuids: Vec<_> = messages.iter().map(|message| message.uuid.as_str()).collect();
        assert_eq!(uuids.len(), 6, "the transcript's three rows plus three sidecar frames");
        assert_eq!(&uuids[..2], &["a1", "u1"], "the dispatch and its result come first");
        assert_eq!(uuids[5], "a2", "and the conversation's later row stays last");
        let mut folded = uuids[2..5].to_vec();
        folded.sort_unstable();
        assert_eq!(
            folded,
            vec!["c1", "c2", "d1"],
            "every sidecar sharing the dispatch sits where it ran, not at the end",
        );
        for absent in ["x1", "y1", "y2", "y3"] {
            assert!(
                !uuids.contains(&absent),
                "'{absent}' has no joinable dispatch and must not be folded",
            );
        }
        assert_eq!(
            messages.iter().filter(|message| message.parent_tool_use_id.is_none()).count(),
            3,
            "the transcript's own rows stay the main thread's",
        );
        for message in messages.iter().filter(|message| message.parent_tool_use_id.is_some()) {
            assert_eq!(
                message.parent_tool_use_id.as_deref(),
                Some("toolu_dispatch"),
                "each folded frame names the dispatch id itself, not the stem or the agent id",
            );
        }
        // The chat-row read takes the session's own rows only: a folded
        // sidecar frame here would be drawn as a chat row no card owns.
        let main_thread =
            read_session_messages_main_thread(config_dir.path(), session_id, Some(directory))
                .messages;
        let main_uuids: Vec<_> = main_thread.iter().map(|message| message.uuid.as_str()).collect();
        assert_eq!(
            main_uuids,
            vec!["a1", "u1", "a2"],
            "the main-thread read leaves every sub-agent frame out",
        );
    }

    /// **A nested dispatch's sidecar folds under the dispatch that owns it.**
    /// A nested dispatch's `Task` call is a call inside the outer agent's
    /// sidecar, never a row the transcript carries, so its sidecar used to
    /// join against whatever the growing message list held: the nested id
    /// when the parent had been spliced first, nothing when the child was
    /// read first. The fold now walks the dispatch chain to the first
    /// dispatch the transcript answers, three levels down included, and
    /// every nested row lands under that expansion.
    ///
    /// The read is taken twice with the meta mtimes swapped: the child may
    /// sort before or after its parent, and neither order may move a row.
    /// Each block is emitted inside the row that fired it, so the outer
    /// agent's first frame, then the nested agent's work, then the outer
    /// agent's result read in the order they ran.
    #[test]
    fn get_session_messages_folds_a_nested_sidecar_under_its_owner() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440002";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(
            &dir,
            session_id,
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_dispatch\",\"name\":\"Agent\",\"input\":{\"prompt\":\"explore\"}}]},\"uuid\":\"a1\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_dispatch\",\"content\":\"done\"}]},\"uuid\":\"u1\"}\n\
             {\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"after\"}]},\"uuid\":\"a2\"}\n",
        );
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        // The outer agent's sidecar: it fired the nested dispatch and holds
        // the result that answers it, which is why the nested sidecar used
        // to join at all.
        fs::write(
            sidecars.join("agent-outer.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-outer.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_inner\",\"name\":\"Agent\",\"input\":{\"prompt\":\"inner\"}}]},\"uuid\":\"o1\"}\n\
             {\"type\":\"user\",\"isSidechain\":true,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_inner\",\"content\":\"inner done\"}]},\"uuid\":\"o2\"}\n",
        )
        .unwrap();
        // The nested agent's sidecar, newer than its parent's.
        fs::write(
            sidecars.join("agent-nested.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_inner\",\"parentAgentId\":\"outer\",\"spawnDepth\":2}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_deep\",\"name\":\"Bash\",\"input\":{\"command\":\"ls\"}}]},\"uuid\":\"n1\"}\n\
             {\"type\":\"user\",\"isSidechain\":true,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_deep\",\"content\":\"out\"}]},\"uuid\":\"n2\"}\n",
        )
        .unwrap();
        // The third level: its dispatch is a call inside the nested agent's
        // sidecar, so only the chain reaches the card.
        fs::write(
            sidecars.join("agent-deep.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_deep\",\"parentAgentId\":\"nested\",\"spawnDepth\":3}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-deep.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"deep\"}]},\"uuid\":\"d1\"}\n",
        )
        .unwrap();

        let read = || get_session_messages(config_dir.path(), session_id, Some(directory)).messages;
        let assert_folded = |messages: &[SessionMessage]| {
            let uuids: Vec<_> = messages.iter().map(|message| message.uuid.as_str()).collect();
            assert_eq!(
                uuids,
                vec!["a1", "u1", "o1", "n1", "d1", "n2", "o2", "a2"],
                "the transcript's rows with each block emitted inside the row that fired it",
            );
            for message in messages.iter().filter(|message| message.parent_tool_use_id.is_some()) {
                assert_eq!(
                    message.parent_tool_use_id.as_deref(),
                    Some("toolu_dispatch"),
                    "every nested frame names the card that owns the dispatch, not the cardless one",
                );
            }
        };

        // Children newer than their parents: the shape the old growing-list
        // fold skipped.
        set_age(&sidecars.join("agent-outer.meta.json"), 600);
        set_age(&sidecars.join("agent-nested.meta.json"), 60);
        set_age(&sidecars.join("agent-deep.meta.json"), 30);
        assert_folded(&read());

        // And the reverse, the measured anomaly (6 of 162 nested sidecars) where
        // the old fold joined the child against its parent's spliced rows and
        // stamped the nested id.
        set_age(&sidecars.join("agent-outer.meta.json"), 30);
        set_age(&sidecars.join("agent-nested.meta.json"), 60);
        set_age(&sidecars.join("agent-deep.meta.json"), 600);
        assert_folded(&read());
    }

    /// **A nested sidecar folds even when its parent's body fell past the
    /// budget.** The chain comes off the metas, not the bodies: reading only
    /// the sidecars inside the budget used to strand a child whose parent was
    /// skipped, and its work vanished from the resume with no row.
    #[test]
    fn a_nested_sidecar_folds_when_its_parent_body_was_skipped() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440004";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(
            &dir,
            session_id,
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_dispatch\",\"name\":\"Agent\",\"input\":{\"prompt\":\"explore\"}}]},\"uuid\":\"a1\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_dispatch\",\"content\":\"done\"}]},\"uuid\":\"u1\"}\n",
        );
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        fs::write(
            sidecars.join("agent-outer.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-outer.jsonl"),
            format!(
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"tool_use\",\"id\":\"toolu_inner\",\"name\":\"Agent\",\"input\":{{\"prompt\":\"inner\"}}}}]}},\"uuid\":\"o1\"}}\n{}",
                " ".repeat(400)
            ),
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_inner\",\"parentAgentId\":\"outer\",\"spawnDepth\":2}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"kept\"}]},\"uuid\":\"n1\"}\n",
        )
        .unwrap();
        // A second child of the same skipped parent: both become roots, and
        // their order must be the one they fired in (oldest first).
        fs::write(
            sidecars.join("agent-second.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_other\",\"parentAgentId\":\"outer\",\"spawnDepth\":2}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-second.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"older\"}]},\"uuid\":\"m1\"}\n",
        )
        .unwrap();
        set_age(&sidecars.join("agent-outer.meta.json"), 600);
        set_age(&sidecars.join("agent-nested.meta.json"), 60);
        set_age(&sidecars.join("agent-second.meta.json"), 120);

        // The budget fits the children's bodies only: the parent's is skipped.
        let transcript = dir.join(format!("{session_id}.jsonl"));
        let (sidecars, links) = subagent_sidecars_with_budget(session_id, &transcript, 300);
        assert!(
            sidecars.iter().all(|(dispatch, _)| dispatch != "toolu_dispatch"),
            "the parent's body is past the budget",
        );
        assert_eq!(links.len(), 3, "but every meta is read for the chain");

        let mut messages = parse_session_messages(fs::File::open(&transcript).unwrap()).messages;
        fold_subagent_sidecars(&mut messages, sidecars, &links, session_id);

        assert_eq!(
            messages.iter().map(|message| message.uuid.as_str()).collect::<Vec<_>>(),
            vec!["a1", "u1", "m1", "n1"],
            "both children fold, the older root first, although the parent's body was skipped",
        );
        for message in messages.iter().filter(|message| message.parent_tool_use_id.is_some()) {
            assert_eq!(
                message.parent_tool_use_id.as_deref(),
                Some("toolu_dispatch"),
                "every child is stamped with the dispatch the transcript answers",
            );
        }
    }

    /// **A child meta with no `parentAgentId` still resolves through the
    /// parent body.** The parent's own rows name the child's dispatch, and
    /// that link is enough.
    #[test]
    fn a_child_meta_without_a_parent_agent_id_resolves_through_the_body() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440006";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(
            &dir,
            session_id,
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_dispatch\",\"name\":\"Agent\",\"input\":{\"prompt\":\"explore\"}}]},\"uuid\":\"a1\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_dispatch\",\"content\":\"done\"}]},\"uuid\":\"u1\"}\n",
        );
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        fs::write(
            sidecars.join("agent-outer.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-outer.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_child\",\"name\":\"Agent\",\"input\":{\"prompt\":\"inner\"}}]},\"uuid\":\"o1\"}\n\
             {\"type\":\"user\",\"isSidechain\":true,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_child\",\"content\":\"ok\"}]},\"uuid\":\"o2\"}\n",
        )
        .unwrap();
        // No parentAgentId: only the parent body names this dispatch.
        fs::write(
            sidecars.join("agent-child.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_child\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-child.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"child\"}]},\"uuid\":\"c1\"}\n",
        )
        .unwrap();
        set_age(&sidecars.join("agent-outer.meta.json"), 600);
        set_age(&sidecars.join("agent-child.meta.json"), 60);

        let messages =
            get_session_messages(config_dir.path(), session_id, Some(directory)).messages;

        assert_eq!(
            messages.iter().map(|message| message.uuid.as_str()).collect::<Vec<_>>(),
            vec!["a1", "u1", "o1", "c1", "o2"],
            "the child folds inside the row that fired it",
        );
        for message in messages.iter().filter(|message| message.parent_tool_use_id.is_some()) {
            assert_eq!(message.parent_tool_use_id.as_deref(), Some("toolu_dispatch"));
        }
    }

    /// **A chain that loops, or loses its parent meta, joins nothing.** Both
    /// shapes are read off disk and either could be torn by a sync; the walk
    /// must terminate and the rows must not land under an id nothing draws.
    #[test]
    fn a_sidecar_chain_with_a_cycle_or_a_missing_parent_joins_nothing() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440005";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(
            &dir,
            session_id,
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"before\"}]},\"uuid\":\"a1\"}\n",
        );
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        let write = |stem: &str, meta: &str| {
            fs::write(sidecars.join(format!("agent-{stem}.meta.json")), meta).unwrap();
            fs::write(
                sidecars.join(format!("agent-{stem}.jsonl")),
                format!(
                    "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{stem}\"}}]}},\"uuid\":\"{stem}\"}}\n"
                ),
            )
            .unwrap();
        };
        // Two sidecars that name each other: neither chain reaches an answer.
        write("a", "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_a\",\"parentAgentId\":\"b\"}");
        write("b", "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_b\",\"parentAgentId\":\"a\"}");
        // A child whose parent meta is absent.
        write(
            "c",
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_c\",\"parentAgentId\":\"ghost\"}",
        );

        let messages =
            get_session_messages(config_dir.path(), session_id, Some(directory)).messages;

        assert_eq!(
            messages.iter().map(|message| message.uuid.as_str()).collect::<Vec<_>>(),
            vec!["a1"],
            "a cycle and a missing parent both resolve to nothing, and nothing loops",
        );
        // The rows above would also vanish for a walk that answered a
        // non-answered id, so pin the resolution itself.
        let mut made_under = HashMap::new();
        made_under.insert("toolu_a".to_owned(), "toolu_b".to_owned());
        made_under.insert("toolu_b".to_owned(), "toolu_a".to_owned());
        made_under.insert("toolu_c".to_owned(), "toolu_ghost".to_owned());
        let mut answered = HashSet::new();
        answered.insert("toolu_top".to_owned());
        assert_eq!(
            owning_dispatch("toolu_a", &answered, &made_under),
            None,
            "a cycle resolves to nothing"
        );
        assert_eq!(owning_dispatch("toolu_b", &answered, &made_under), None);
        assert_eq!(
            owning_dispatch("toolu_c", &answered, &made_under),
            None,
            "a missing parent resolves to nothing",
        );
        made_under.insert("toolu_top_child".to_owned(), "toolu_top".to_owned());
        assert_eq!(
            owning_dispatch("toolu_top_child", &answered, &made_under),
            Some("toolu_top"),
            "a chain that reaches an answered dispatch resolves to it",
        );
    }

    /// A sidecar whose chain never reaches a dispatch the transcript answers
    /// joins nothing: folding it under an id no card owns would put rows in
    /// the conversation that draw nowhere.
    #[test]
    fn a_sidecar_nested_under_an_unanswered_dispatch_joins_nothing() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440003";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        // The outer dispatch has no result row: nothing answers it.
        write_session_jsonl(
            &dir,
            session_id,
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_dispatch\",\"name\":\"Agent\",\"input\":{\"prompt\":\"explore\"}}]},\"uuid\":\"a1\"}\n",
        );
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        fs::write(
            sidecars.join("agent-outer.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-outer.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_inner\",\"name\":\"Agent\",\"input\":{\"prompt\":\"inner\"}}]},\"uuid\":\"o1\"}\n",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_inner\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"nested\"}]},\"uuid\":\"n1\"}\n",
        )
        .unwrap();

        let messages =
            get_session_messages(config_dir.path(), session_id, Some(directory)).messages;

        assert_eq!(
            messages.iter().map(|message| message.uuid.as_str()).collect::<Vec<_>>(),
            vec!["a1"],
            "neither sidecar has a row the transcript answers",
        );
    }

    /// The read budget bounds the parse: a sidecar larger than the budget is
    /// skipped while a smaller one is still read. A resume otherwise opens
    /// and parses every sidecar the session ever wrote, and most are older
    /// than the window the conversation keeps (#1763).
    #[test]
    fn subagent_sidecars_stop_at_the_read_budget() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440001";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(&dir, session_id, "");
        let transcript = dir.join(format!("{session_id}.jsonl"));
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        let write_sidecar = |stem: &str, uuid: &str, pad: usize| {
            fs::write(
                sidecars.join(format!("{stem}.meta.json")),
                "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_a\"}",
            )
            .unwrap();
            fs::write(
                sidecars.join(format!("{stem}.jsonl")),
                format!(
                    "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}]}},\"uuid\":\"{uuid}\"}}\n{}",
                    " ".repeat(pad)
                ),
            )
            .unwrap();
        };
        write_sidecar("agent-small", "s1", 0);
        write_sidecar("agent-large", "l1", 400);

        let (sidecars, _) = subagent_sidecars_with_budget(session_id, &transcript, 200);
        let uuids: Vec<_> =
            sidecars.iter().flat_map(|(_, rows)| rows.iter().map(|row| row.uuid.clone())).collect();

        assert!(uuids.iter().any(|uuid| uuid == "s1"), "a sidecar inside the budget is read");
        assert!(
            !uuids.iter().any(|uuid| uuid == "l1"),
            "a sidecar past the budget is skipped rather than parsed",
        );
    }

    /// **One line per scan, not one per sidecar.** A spent budget skips every
    /// remaining sidecar, and the old read wrote a line for each - so one
    /// read of a session holding thirty sidecars wrote thirty lines for one
    /// fact, and a caller repeating the read wrote the set again on every
    /// pass (measured 2026-12-04: 45,420 `subagent_sidecar_budget_skipped`
    /// lines over 2 min 13 s). The read says it once, with the count.
    #[test]
    fn a_spent_sidecar_budget_is_logged_once_per_scan() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440005";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(&dir, session_id, "");
        let transcript = dir.join(format!("{session_id}.jsonl"));
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        for at in 0..3 {
            fs::write(
                sidecars.join(format!("agent-{at}.meta.json")),
                "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_a\"}",
            )
            .unwrap();
            fs::write(
                sidecars.join(format!("agent-{at}.jsonl")),
                format!(
                    "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}]}},\"uuid\":\"s{at}\"}}\n{}",
                    " ".repeat(400)
                ),
            )
            .unwrap();
        }

        let log = capture_debug_logs(|| {
            let (sidecars, _) = subagent_sidecars_with_budget(session_id, &transcript, 200);
            assert!(sidecars.is_empty(), "every sidecar is past the budget");
        });
        let lines: Vec<&str> = log.lines().filter(|line| line.contains("budget_skipped")).collect();

        assert_eq!(lines.len(), 1, "the whole scan writes one record: {log}");
        assert!(lines[0].contains("DEBUG"), "at a level the scan's default filter keeps: {log}");
        assert!(lines[0].contains("skipped=3"), "and it carries the count: {log}");

        // One skip is still one record, and still names the count.
        let one = capture_debug_logs(|| {
            let _ = subagent_sidecars_with_budget(session_id, &transcript, 1200);
        });
        let one_skip: Vec<&str> =
            one.lines().filter(|line| line.contains("budget_skipped")).collect();
        assert_eq!(one_skip.len(), 1, "a scan that skips one sidecar writes one record: {one}");
        assert!(one_skip[0].contains("skipped=1"), "with its count: {one}");

        // **The negative control**: a budget that admits everything has
        // nothing to report, so the guard is what keeps the record off.
        let fits = capture_debug_logs(|| {
            let _ = subagent_sidecars_with_budget(session_id, &transcript, u64::MAX);
        });
        assert!(
            !fits.contains("budget_skipped"),
            "a scan whose budget fits every sidecar logs no skip: {fits}",
        );
    }

    /// **A revision sees every file the read opens.** The transcript's own
    /// stamp and each sidecar's meta and body; a read reused under an equal
    /// revision has to be the same bytes, or a repair would serve rows the
    /// file no longer holds. The sidecar cases are the ones a transcript-only
    /// stamp would miss: a sub-agent appends to its body, or its meta is
    /// rewritten, while the session's own transcript stands still.
    #[test]
    fn a_transcript_revision_moves_when_any_read_file_moves() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440006";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(&dir, session_id, "");
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        let write_sidecar = |stem: &str| {
            fs::write(
                sidecars.join(format!("{stem}.meta.json")),
                "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_a\"}",
            )
            .unwrap();
            fs::write(sidecars.join(format!("{stem}.jsonl")), "{\"type\":\"user\"}\n").unwrap();
        };
        write_sidecar("agent-one");
        write_sidecar("agent-two");

        // **The traversal target exists**, so `None` can only come from the
        // uuid guard: a pre-guard lookup would resolve `../escape` to this
        // file and find it.
        fs::write(config_dir.path().join("projects").join("escape.jsonl"), "{}").unwrap();
        assert!(
            transcript_revision(config_dir.path(), "../escape", Some(directory)).is_none(),
            "a non-uuid id is refused rather than resolved into a path that exists",
        );
        let first = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        // **The listing is ordered**, because two listings of the same
        // directory must compare equal whatever order `read_dir` returns.
        let names: Vec<String> =
            first.sidecars.iter().map(|(name, ..)| name.to_string_lossy().into_owned()).collect();
        assert_eq!(
            names,
            vec![
                "agent-one.jsonl",
                "agent-one.meta.json",
                "agent-two.jsonl",
                "agent-two.meta.json",
            ],
            "the sidecar listing is sorted by name",
        );
        assert_eq!(
            first,
            transcript_revision(config_dir.path(), session_id, Some(directory))
                .expect("the transcript is there"),
            "an unchanged set of files is one revision",
        );

        let mut transcript = fs::read_to_string(dir.join(format!("{session_id}.jsonl"))).unwrap();
        transcript.push_str("{\"type\":\"user\"}\n");
        fs::write(dir.join(format!("{session_id}.jsonl")), transcript).unwrap();
        let transcript_moved = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        assert_ne!(first, transcript_moved, "a transcript append is a new revision");

        let mut body = fs::read_to_string(sidecars.join("agent-one.jsonl")).unwrap();
        body.push_str("{\"type\":\"user\"}\n");
        fs::write(sidecars.join("agent-one.jsonl"), body).unwrap();
        let body_moved = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        assert_ne!(
            transcript_moved, body_moved,
            "a sidecar body append is a new revision even though the transcript stood still",
        );

        fs::write(
            sidecars.join("agent-two.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_b\",\"note\":\"rewritten\"}",
        )
        .unwrap();
        let meta_moved = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        assert_ne!(
            body_moved, meta_moved,
            "a sidecar meta rewrite is a new revision even though every other file stood still",
        );

        // **A rewrite of the same length.** Only the mtime moves, which is the
        // half a size-only stamp would miss; the content differs by one byte.
        // The mtime is set explicitly, so the assertion does not lean on the
        // clock stepping between two writes a few hundred microseconds apart.
        let prior = fs::read_to_string(sidecars.join("agent-two.meta.json")).unwrap();
        let rewritten = prior.replace("toolu_b", "toolu_c");
        assert_eq!(rewritten.len(), prior.len(), "the rewrite keeps the file's length");
        fs::write(sidecars.join("agent-two.meta.json"), rewritten).unwrap();
        set_age(&sidecars.join("agent-two.meta.json"), 120);
        let mtime_moved = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        assert_ne!(meta_moved, mtime_moved, "a same-length rewrite is still a new revision");

        // **The transcript's own mtime half**, which the sidecar case above
        // does not reach: a same-length rewrite of the transcript itself
        // moves only its timestamp.
        let transcript_path = dir.join(format!("{session_id}.jsonl"));
        let before = fs::read_to_string(&transcript_path).unwrap();
        let rewritten_transcript = before.replace("\"user\"", "\"xxer\"");
        assert_eq!(rewritten_transcript.len(), before.len(), "the rewrite keeps the length");
        assert_ne!(rewritten_transcript, before, "and changes a byte");
        fs::write(&transcript_path, rewritten_transcript).unwrap();
        set_age(&transcript_path, 90);
        let transcript_mtime_moved =
            transcript_revision(config_dir.path(), session_id, Some(directory))
                .expect("the transcript is there");
        assert_ne!(
            mtime_moved, transcript_mtime_moved,
            "a same-length transcript rewrite moves the revision through its mtime",
        );
    }

    /// **A symlinked sidecar is sized and keyed by its target.** The read
    /// opens and sizes a body through `fs::metadata`, which follows the
    /// link; a revision that stat'd the link itself would count the target
    /// path's length and miss an append to the target.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_sidecar_is_sized_and_keyed_by_its_target() {
        use std::io::Write as _;

        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440007";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(&dir, session_id, "");
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        let targets = config_dir.path().join("targets");
        fs::create_dir_all(&targets).unwrap();
        let target = targets.join("agent-body.jsonl");
        fs::write(&target, vec![b'x'; 1000]).unwrap();
        std::os::unix::fs::symlink(&target, sidecars.join("agent-body.jsonl")).unwrap();

        let transcript_len = fs::metadata(dir.join(format!("{session_id}.jsonl"))).unwrap().len();
        let first = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        assert_eq!(
            first.parsed_bytes(),
            transcript_len + 1000,
            "the target's bytes are counted, not the link's own length",
        );

        fs::OpenOptions::new().append(true).open(&target).unwrap().write_all(b"y").unwrap();
        let moved = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        assert_ne!(first, moved, "an append to the target moves the revision");

        // **The mtime half, alone.** The append above is dominated by the
        // length; a revision that counted the target's bytes but keyed them
        // by the link's own stamp would pass it. A same-length rewrite of
        // the target, with its stamp set explicitly, must move the revision
        // even though nothing changed size.
        let before = fs::read(&target).unwrap();
        let rewritten: Vec<u8> =
            before.iter().map(|byte| if *byte == b'x' { b'z' } else { *byte }).collect();
        assert_eq!(rewritten.len(), before.len(), "the rewrite keeps the length");
        assert_ne!(rewritten, before, "and changes bytes");
        fs::write(&target, rewritten).unwrap();
        let when = std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(120))
            .expect("the test clock has two minutes to give");
        fs::File::options()
            .write(true)
            .open(&target)
            .expect("open for its mtime")
            .set_modified(when)
            .expect("set its mtime");
        let mtime_moved = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        assert_ne!(
            moved, mtime_moved,
            "a same-length target rewrite moves the revision through its mtime",
        );
    }

    /// **The sidecar sort follows the link, as the revision does.** A
    /// symlinked meta whose target has an old stamp must not sort ahead of a
    /// newer real meta on the link's own creation time; and retargeting the
    /// link, which moves only the link's stamp, must change neither the
    /// revision nor the read's order.
    #[cfg(unix)]
    #[test]
    fn the_sidecar_meta_sort_follows_the_link_like_the_revision() {
        const META_BODY: &str = "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_link\"}";
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440008";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(&dir, session_id, "");
        let transcript = dir.join(format!("{session_id}.jsonl"));
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        let targets = config_dir.path().join("targets");
        fs::create_dir_all(&targets).unwrap();

        let real_meta = sidecars.join("agent-real.meta.json");
        fs::write(&real_meta, "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_real\"}").unwrap();
        fs::write(
            sidecars.join("agent-real.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"x\"}]},\"uuid\":\"r1\"}\n",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-link.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"x\"}]},\"uuid\":\"l1\"}\n",
        )
        .unwrap();

        // The linked meta's target is the older stamp; the link itself is
        // created now. Both targets share one fingerprint for the retarget.
        let target_meta = targets.join("link-target.meta.json");
        let other_meta = targets.join("other-target.meta.json");
        for path in [&target_meta, &other_meta] {
            fs::write(path, META_BODY).unwrap();
        }
        let when = std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(600))
            .expect("the test clock has ten minutes to give");
        for path in [&target_meta, &other_meta] {
            fs::File::options()
                .write(true)
                .open(path)
                .expect("open for its mtime")
                .set_modified(when)
                .expect("set its mtime");
        }
        set_age(&real_meta, 300);
        let link = sidecars.join("agent-link.meta.json");
        std::os::unix::fs::symlink(&target_meta, &link).unwrap();

        // The revision records the target's stamp for the linked meta: older
        // than the real meta's.
        let first = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        let stamp_of = |name: &str| {
            first
                .sidecars
                .iter()
                .find(|(held, ..)| held.to_string_lossy() == name)
                .and_then(|(.., modified)| *modified)
        };
        let real_stamp = stamp_of("agent-real.meta.json").expect("the real meta is listed");
        let link_stamp = stamp_of("agent-link.meta.json").expect("the linked meta is listed");
        assert!(
            link_stamp < real_stamp,
            "the linked meta carries its target's older stamp, not the link's creation time",
        );

        // One body fits the budget: the read must take the newer real meta's.
        let budget = fs::metadata(sidecars.join("agent-real.jsonl")).unwrap().len();
        let uuids = || {
            let (sidecars, _) = subagent_sidecars_with_budget(session_id, &transcript, budget);
            sidecars
                .iter()
                .flat_map(|(_, rows)| rows.iter().map(|row| row.uuid.clone()))
                .collect::<Vec<_>>()
        };
        let before = uuids();
        assert!(before.iter().any(|uuid| uuid == "r1"), "the real meta sorts first: {before:?}");
        assert!(
            !before.iter().any(|uuid| uuid == "l1"),
            "the linked meta is behind it: {before:?}"
        );

        // **A retarget moves only the link.** Both targets share length and
        // stamp, so the followed key does not move and the read orders the
        // same, even though the link was recreated now.
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&other_meta, &link).unwrap();
        let retargeted = transcript_revision(config_dir.path(), session_id, Some(directory))
            .expect("the transcript is there");
        assert_eq!(first, retargeted, "a retarget with an equal target fingerprint keeps the key");
        assert_eq!(uuids(), before, "and the read orders the same");
    }

    /// **The budget spends on the newest sidecars first.** A sidecar past
    /// the budget keeps its dispatch alone, and the sidecars beyond the
    /// conversation window are the oldest ones - so a read that kept the
    /// oldest would bring back exactly the #1763 symptom at the newest edge.
    #[test]
    fn subagent_sidecars_spend_the_budget_on_the_newest_first() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440002";
        let directory = "/Users/me/Projects/playground";
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(&dir, session_id, "");
        let transcript = dir.join(format!("{session_id}.jsonl"));
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        let write_sidecar = |stem: &str, uuid: &str| {
            fs::write(
                sidecars.join(format!("{stem}.meta.json")),
                "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_a\"}",
            )
            .unwrap();
            fs::write(
                sidecars.join(format!("{stem}.jsonl")),
                format!(
                    "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}]}},\"uuid\":\"{uuid}\"}}\n"
                ),
            )
            .unwrap();
        };
        write_sidecar("agent-older", "old");
        write_sidecar("agent-newer", "new");
        set_age(&sidecars.join("agent-older.meta.json"), 600);
        set_age(&sidecars.join("agent-newer.meta.json"), 60);
        let one = fs::metadata(sidecars.join("agent-newer.jsonl")).unwrap().len();

        let (sidecars, _) = subagent_sidecars_with_budget(session_id, &transcript, one);
        let uuids: Vec<_> =
            sidecars.iter().flat_map(|(_, rows)| rows.iter().map(|row| row.uuid.clone())).collect();

        assert!(uuids.iter().any(|uuid| uuid == "new"), "the newest sidecar is read");
        assert!(
            !uuids.iter().any(|uuid| uuid == "old"),
            "an older sidecar past the budget is skipped, not kept in place of the newest",
        );
    }

    /// A session transcript plus its `subagents/` directory, so an on-demand
    /// dispatch sidecar read can place the project from `(session_id,
    /// directory)`.
    fn dispatch_sidecar_fixture(session_id: &str, directory: &str) -> (tempfile::TempDir, PathBuf) {
        let config_dir = tempfile::tempdir().unwrap();
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(
            &dir,
            session_id,
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_dispatch\",\"name\":\"Agent\",\"input\":{\"prompt\":\"explore\"}}]},\"uuid\":\"a1\"}\n",
        );
        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        (config_dir, sidecars)
    }

    /// The id a frame the dispatch sidecar tests build carries.
    fn served_uuid(message: &forge_primitives::Message) -> Option<&str> {
        match message {
            forge_primitives::Message::User { uuid, .. }
            | forge_primitives::Message::Assistant { uuid, .. } => uuid.as_deref(),
            forge_primitives::Message::StopHookSummary { uuid, .. }
            | forge_primitives::Message::PermissionDenied { uuid, .. } => Some(uuid.as_str()),
            _ => None,
        }
    }

    /// One assistant sidecar row line, padded with `pad` bytes of text after
    /// a `row ` prefix.
    fn sidecar_text_row_line(uuid: &str, pad: usize) -> String {
        format!(
            "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{uuid}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"row {}\"}}]}},\"uuid\":\"{uuid}\"}}\n",
            "x".repeat(pad),
        )
    }

    /// One assistant sidecar row line whose turn calls `dispatch`.
    fn sidecar_naming_row_line(uuid: &str, dispatch: &str) -> String {
        format!(
            "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{uuid}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"tool_use\",\"id\":\"{dispatch}\",\"name\":\"Agent\",\"input\":{{\"prompt\":\"child\"}}}}]}},\"uuid\":\"{uuid}\"}}\n"
        )
    }

    /// A root sidecar of `root_rows` small rows naming `toolu_child` at
    /// `naming_at`, and a child sidecar of thirty rows of about 50 KB each.
    /// The child body spans more than one read window, so its newest window
    /// loads `c11..c30` while `c1..c10` stay unread.
    fn nested_dispatch_sidecar_fixture(
        session_id: &str,
        directory: &str,
        root_rows: usize,
        naming_at: usize,
    ) -> (tempfile::TempDir, PathBuf) {
        use std::fmt::Write as _;
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-root.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-child.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_child\",\"parentAgentId\":\"root\"}",
        )
        .unwrap();
        let mut root = String::new();
        for at in 0..root_rows {
            if at == naming_at {
                let _ =
                    write!(root, "{}", sidecar_naming_row_line(&format!("r{at}"), "toolu_child"));
            } else {
                let _ = write!(root, "{}", sidecar_text_row_line(&format!("r{at}"), 0));
            }
        }
        fs::write(sidecars.join("agent-root.jsonl"), root).unwrap();
        let mut child = String::new();
        for at in 1..=30 {
            let _ = write!(child, "{}", sidecar_text_row_line(&format!("c{at}"), 50_000));
        }
        assert!(
            u64::try_from(child.len()).unwrap() > SPAN_STEP_BYTES,
            "precondition: the child body spans more than its first window",
        );
        fs::write(sidecars.join("agent-child.jsonl"), child).unwrap();
        (config_dir, sidecars)
    }

    /// Walk a dispatch's sidecar pages from the newest end, passing each
    /// returned cursor's bare uuid as the next `before`, until a page carries
    /// no cursor. Each page answers with its served uuids and its cursor.
    fn walk_dispatch_sidecar_pages(
        config_dir: &Path,
        session_id: &str,
        directory: &str,
        rows_wanted: usize,
    ) -> Vec<(Vec<String>, Option<String>)> {
        let mut pages = Vec::new();
        let mut before: Option<String> = None;
        loop {
            let page = dispatch_sidecar_rows(
                config_dir,
                session_id,
                Some(directory),
                "toolu_dispatch",
                before.as_deref(),
                rows_wanted,
            )
            .expect("every page of the walk answers");
            let cursor = page.cursor;
            pages.push((
                page.messages.iter().filter_map(served_uuid).map(str::to_owned).collect::<Vec<_>>(),
                cursor.clone(),
            ));
            let Some(cursor) = cursor else {
                break;
            };
            let bare = cursor.strip_prefix("u:").expect("a u:<uuid> cursor");
            before = Some(bare.to_owned());
            assert!(pages.len() < 32, "the walk reaches a page with no cursor");
        }
        pages
    }

    /// **The composition reports each unread source's frontier and the
    /// non-root blocks the loaded rows do not place inline.** A child named by
    /// a loaded root row lands directly after that row with a frontier at its
    /// first emitted row; a child no loaded row names is unplaced and emits
    /// after the roots, its frontier at that index when it has unread bytes.
    #[test]
    fn a_dispatch_sidecar_composition_reports_frontiers_and_unplaced() {
        let dir = tempfile::tempdir().unwrap();
        let body = dir.path().join("agent-body.jsonl");
        fs::write(&body, sidecar_text_row_line("body", 0)).unwrap();
        let len = fs::metadata(&body).unwrap().len();
        let row = |uuid: &str, naming: Option<&str>| {
            let line = match naming {
                Some(dispatch) => sidecar_naming_row_line(uuid, dispatch),
                None => sidecar_text_row_line(uuid, 0),
            };
            session_row(&line).expect("a transcript row")
        };
        let source =
            |dispatch: &str, is_root: bool, rows: Vec<SessionMessage>, reached_start: bool| {
                let mut budget = DispatchSidecarBudget::new(len);
                let file = fs::File::open(&body).unwrap();
                let mut reader =
                    SidecarWindowReader::open(file, len, &mut budget).expect("a small body fits");
                reader.rows = rows;
                reader.reached_start = reached_start;
                DispatchSidecarSource {
                    path: body.clone(),
                    dispatch: dispatch.to_owned(),
                    is_root,
                    reader,
                }
            };

        let root_named = source(
            "toolu_dispatch",
            true,
            vec![row("r0", Some("toolu_child")), row("r1", None)],
            true,
        );
        let child_open = source("toolu_child", false, vec![row("c0", None)], false);
        let sources = vec![root_named, child_open];
        let composition = compose_dispatch_blocks(&sources, &[0, 1]);
        assert_eq!(
            composition.rows.iter().map(|row| row.uuid.as_str()).collect::<Vec<_>>(),
            vec!["r0", "c0", "r1"],
        );
        assert!(composition.unplaced.is_empty(), "the naming row places the child inline");
        assert_eq!(
            composition.frontiers,
            vec![1],
            "the child's unread rows sit before its first emitted index",
        );

        let root_unnamed =
            source("toolu_dispatch", true, vec![row("r0", None), row("r1", None)], true);
        let child_closed = source("toolu_child", false, vec![row("c0", None)], true);
        let sources = vec![root_unnamed, child_closed];
        let composition = compose_dispatch_blocks(&sources, &[0, 1]);
        assert_eq!(
            composition.rows.iter().map(|row| row.uuid.as_str()).collect::<Vec<_>>(),
            vec!["r0", "r1", "c0"],
            "a child no loaded row names emits after the roots",
        );
        assert_eq!(composition.unplaced, vec![1], "the child is unplaced");
        assert!(composition.frontiers.is_empty(), "every source reached its start");

        let root_unnamed =
            source("toolu_dispatch", true, vec![row("r0", None), row("r1", None)], true);
        let child_open = source("toolu_child", false, vec![row("c0", None)], false);
        let sources = vec![root_unnamed, child_open];
        let composition = compose_dispatch_blocks(&sources, &[0, 1]);
        assert_eq!(
            composition.rows.iter().map(|row| row.uuid.as_str()).collect::<Vec<_>>(),
            vec!["r0", "r1", "c0"],
        );
        assert_eq!(composition.unplaced, vec![1]);
        assert_eq!(
            composition.frontiers,
            vec![2],
            "the unplaced child with unread bytes has its frontier at its emitted index",
        );
    }

    /// **One dispatch's sidecar rows answer on demand with the dispatch
    /// stamped.** A cold seat expanding a dispatch row reads only that
    /// dispatch's sidecar: the root's frames come oldest first, the typed
    /// envelopes carry `parent_tool_use_id` and the system frames the task
    /// tracker stamps keep it in extras.
    #[test]
    fn a_dispatch_sidecar_read_serves_its_rows_with_the_dispatch_stamped() {
        let session_id = "550e8400-e29b-41d4-a716-446655440007";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-root.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-root.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_r1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"reading\"}]},\"uuid\":\"r1\"}\n\
             {\"type\":\"user\",\"isSidechain\":true,\"message\":{\"role\":\"user\",\"content\":\"done\"},\"uuid\":\"r2\"}\n\
             {\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"hookCount\":1,\"hookInfos\":[],\"hookErrors\":[],\"hasOutput\":false,\"level\":\"suggestion\",\"preventedContinuation\":false,\"sessionId\":\"s1\",\"uuid\":\"r3\"}\n\
             {\"type\":\"system\",\"subtype\":\"permission_denied\",\"tool_name\":\"Bash\",\"tool_use_id\":\"toolu_child\",\"message\":\"denied\",\"sessionId\":\"s1\",\"uuid\":\"r4\"}\n\
             {\"type\":\"system\",\"subtype\":\"informational\",\"content\":\"note\",\"level\":\"info\",\"sessionId\":\"s1\",\"uuid\":\"r5\"}\n",
        )
        .unwrap();

        let rows = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            50,
        )
        .expect("the dispatch's sidecar rows");
        let uuids: Vec<_> = rows.messages.iter().filter_map(served_uuid).collect();
        assert_eq!(uuids, vec!["r1", "r2", "r3", "r4"]);
        assert_eq!(rows.cursor, None, "the whole sidecar fits one page");
        for message in &rows.messages {
            assert_eq!(
                forge_primitives::messages::dispatch_parent(message),
                Some("toolu_dispatch"),
                "every served row is stamped where dispatch_parent reads the parent",
            );
            match message {
                forge_primitives::Message::Assistant {
                    parent_tool_use_id,
                    session_id: seeded,
                    ..
                }
                | forge_primitives::Message::User {
                    parent_tool_use_id, session_id: seeded, ..
                } => {
                    assert_eq!(parent_tool_use_id.as_deref(), Some("toolu_dispatch"));
                    assert_eq!(seeded, session_id);
                }
                forge_primitives::Message::StopHookSummary { parent_tool_use_id, .. } => {
                    assert_eq!(parent_tool_use_id.as_deref(), Some("toolu_dispatch"));
                }
                forge_primitives::Message::PermissionDenied { extras, .. } => {
                    assert_eq!(
                        extras.get("parent_tool_use_id").and_then(Value::as_str),
                        Some("toolu_dispatch"),
                    );
                }
                forge_primitives::Message::System { subtype, data, .. } => {
                    assert_eq!(subtype, "informational");
                    assert_eq!(
                        data.get("parent_tool_use_id").and_then(Value::as_str),
                        Some("toolu_dispatch"),
                        "a generic system row is stamped in its payload",
                    );
                }
                other => panic!("unexpected frame: {other:?}"),
            }
        }
    }

    /// **A nested sidecar's rows land at the row that fired them.** The
    /// child sidecar is reached through its meta's `parentAgentId` chain and
    /// emitted inline by emit_sidecar_tree, deep descendants included, all
    /// stamped with the root dispatch.
    #[test]
    fn a_dispatch_sidecar_read_emits_a_nested_sidecar_under_its_root_row() {
        let session_id = "550e8400-e29b-41d4-a716-446655440008";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-outer.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-outer.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_o1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_inner\",\"name\":\"Agent\",\"input\":{\"prompt\":\"inner\"}}]},\"uuid\":\"o1\"}\n\
             {\"type\":\"user\",\"isSidechain\":true,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_inner\",\"content\":\"inner done\"}]},\"uuid\":\"o2\"}\n",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_inner\",\"parentAgentId\":\"outer\",\"spawnDepth\":2}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_n1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_deep\",\"name\":\"Bash\",\"input\":{\"command\":\"ls\"}}]},\"uuid\":\"n1\"}\n\
             {\"type\":\"user\",\"isSidechain\":true,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_deep\",\"content\":\"out\"}]},\"uuid\":\"n2\"}\n",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-deep.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_deep\",\"parentAgentId\":\"nested\",\"spawnDepth\":3}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-deep.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_d1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"deep\"}]},\"uuid\":\"d1\"}\n",
        )
        .unwrap();
        // The grandchild is newest, so the chain cannot lean on mtimes.
        set_age(&sidecars.join("agent-outer.meta.json"), 600);
        set_age(&sidecars.join("agent-nested.meta.json"), 120);
        set_age(&sidecars.join("agent-deep.meta.json"), 30);

        let rows = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            50,
        )
        .expect("the dispatch's sidecar chain");
        let uuids: Vec<_> = rows.messages.iter().filter_map(served_uuid).collect();
        assert_eq!(uuids, vec!["o1", "n1", "d1", "n2", "o2"]);
        for message in &rows.messages {
            let parent = match message {
                forge_primitives::Message::Assistant { parent_tool_use_id, .. }
                | forge_primitives::Message::User { parent_tool_use_id, .. } => {
                    parent_tool_use_id.as_deref()
                }
                other => panic!("unexpected frame: {other:?}"),
            };
            assert_eq!(parent, Some("toolu_dispatch"));
        }
    }

    /// **A nested dispatch's call row resolves from the parent sidecar.**
    /// The parent agent wrote the nested `Agent` call into its own sidecar,
    /// not the main transcript, so the nested dispatch's page carries that
    /// call frame as its own first.
    #[test]
    fn a_nested_dispatch_sidecar_read_resolves_its_call_row_from_the_parent_sidecar() {
        let session_id = "550e8400-e29b-41d4-a716-446655440019";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-outer.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-outer.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_call\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_nested\",\"name\":\"Agent\",\"input\":{\"prompt\":\"nested\"}}]},\"uuid\":\"o0\"}\n\
             {\"type\":\"user\",\"isSidechain\":true,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_nested\",\"content\":\"done\"}]},\"uuid\":\"o1\"}\n",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_nested\",\"parentAgentId\":\"outer\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_n1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"inner\"}]},\"uuid\":\"n1\"}\n",
        )
        .unwrap();

        let rows = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_nested",
            None,
            50,
        )
        .expect("the nested dispatch's sidecar");
        assert_eq!(rows.own_count, 1, "the nested call frame leads the page");
        let call = &rows.messages[0];
        let forge_primitives::Message::Assistant { message, parent_tool_use_id, .. } = call else {
            panic!("expected the parent-sidecar Assistant call row, got {call:?}");
        };
        assert!(parent_tool_use_id.is_none(), "an own call frame is unparented");
        assert!(
            message.content.iter().any(|block| matches!(
                block,
                forge_primitives::ContentBlock::ToolUse { id, name, .. }
                    if id == "toolu_nested" && name == "Agent"
            )),
            "the own frame is the nested Agent call: {message:?}",
        );
        let uuids: Vec<_> = rows.messages[1..].iter().filter_map(served_uuid).collect();
        assert_eq!(uuids, vec!["n1"], "the nested sidecar's rows follow the call frame");
        assert_eq!(rows.cursor, None);
    }

    /// **A repeated nested sidecar read resolves its call row from the memo**
    /// rather than walking the parent sidecar body again.
    #[test]
    fn a_repeated_nested_dispatch_call_row_read_hits_the_memo() {
        let session_id = "550e8400-e29b-41d4-a716-446655440024";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        dispatch_call_row_cache().lock().expect("the call-row memo").clear();
        fs::write(
            sidecars.join("agent-outer.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let outer_body = sidecars.join("agent-outer.jsonl");
        fs::write(
            &outer_body,
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_call\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_nested\",\"name\":\"Agent\",\"input\":{\"prompt\":\"nested\"}}]},\"uuid\":\"o0\"}\n\
             {\"type\":\"user\",\"isSidechain\":true,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_nested\",\"content\":\"done\"}]},\"uuid\":\"o1\"}\n",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_nested\",\"parentAgentId\":\"outer\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_n1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"inner\"}]},\"uuid\":\"n1\"}\n",
        )
        .unwrap();

        let read = || {
            dispatch_sidecar_rows(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_nested",
                None,
                50,
            )
            .expect("the nested dispatch's sidecar")
        };
        let first = read();
        assert_eq!(
            served_uuid(&first.messages[0]),
            Some("o0"),
            "the nested call row opens the page"
        );
        let original = fs::metadata(&outer_body).unwrap();
        let original_modified = original.modified().unwrap();
        let swapped =
            fs::read_to_string(&outer_body).unwrap().replace("\"uuid\":\"o0\"", "\"uuid\":\"o9\"");
        assert_eq!(
            swapped.len(),
            usize::try_from(original.len()).expect("the length fits"),
            "precondition: same length",
        );
        fs::write(&outer_body, &swapped).unwrap();
        let handle = fs::OpenOptions::new().write(true).open(&outer_body).unwrap();
        handle.set_modified(original_modified).unwrap();
        let unchanged = fs::metadata(&outer_body).unwrap();
        assert_eq!(unchanged.len(), original.len(), "precondition: the length still matches");
        assert_eq!(
            unchanged.modified().unwrap(),
            original_modified,
            "precondition: the mtime was restored",
        );
        let cached = read();
        assert_eq!(
            served_uuid(&cached.messages[0]),
            Some("o0"),
            "a repeated nested read answers its parent call row from the memo",
        );
    }

    /// **A repeated store-path nested call-frame lookup answers from the memo**
    /// without rescanning the sidecar meta directory; a rewritten ancestor
    /// body, a directory change and an evicted key each re-read it.
    #[test]
    fn a_store_path_nested_call_frame_lookup_memoises_the_meta_directory_scan() {
        use std::time::{Duration, SystemTime};
        let session_id = "550e8400-e29b-41d4-a716-446655440025";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        dispatch_call_row_cache().lock().expect("the call-row memo").clear();
        dispatch_parent_chain_cache().lock().expect("the parent-chain memo").clear();
        fs::write(
            sidecars.join("agent-outer.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let outer_body = sidecars.join("agent-outer.jsonl");
        fs::write(
            &outer_body,
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_call\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_nested\",\"name\":\"Agent\",\"input\":{\"prompt\":\"nested\"}}]},\"uuid\":\"o0\"}\n",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_nested\",\"parentAgentId\":\"outer\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-nested.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_n1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"inner\"}]},\"uuid\":\"n1\"}\n",
        )
        .unwrap();
        // Set the directory mtime back before reading it, so the later meta
        // write moves it by a minute whatever the filesystem's tick is.
        fs::File::open(&sidecars)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let dir_modified = fs::metadata(&sidecars).unwrap().modified().unwrap();
        let lookup =
            || dispatch_call_frame(config_dir.path(), session_id, Some(directory), "toolu_nested");

        let before = dispatch_parent_chain_meta_scans();
        let first = lookup().expect("the nested call frame");
        assert_eq!(served_uuid(&first), Some("o0"), "the parent sidecar carries the call row");
        assert_eq!(
            dispatch_parent_chain_meta_scans() - before,
            1,
            "the first store-path lookup scans the meta directory once",
        );

        let repeated = lookup().expect("the nested call frame again");
        assert_eq!(served_uuid(&repeated), Some("o0"));
        assert_eq!(
            dispatch_parent_chain_meta_scans() - before,
            1,
            "a repeated lookup answers from the memo without rescanning the directory",
        );

        // A rewritten ancestor body misses the memo on its identity while the
        // directory mtime is unchanged.
        fs::write(
            &outer_body,
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_call\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_nested\",\"name\":\"Agent\",\"input\":{\"prompt\":\"nested and longer\"}}]},\"uuid\":\"o9\"}\n",
        )
        .unwrap();
        assert_eq!(
            fs::metadata(&sidecars).unwrap().modified().unwrap(),
            dir_modified,
            "precondition: rewriting a body leaves the directory mtime alone",
        );
        let after_rewrite = lookup().expect("the nested call frame after the body rewrite");
        assert_eq!(served_uuid(&after_rewrite), Some("o9"), "the rewritten body's row is served");
        assert_eq!(
            dispatch_parent_chain_meta_scans() - before,
            2,
            "a rewritten ancestor body misses the memo and rescans the directory",
        );

        fs::write(
            sidecars.join("agent-extra.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_extra\"}",
        )
        .unwrap();
        let changed = fs::metadata(&sidecars).unwrap().modified().unwrap();
        assert_ne!(changed, dir_modified, "precondition: adding a meta moves the directory mtime");
        let after_change = lookup().expect("the nested call frame after the directory change");
        assert_eq!(served_uuid(&after_change), Some("o9"));
        assert_eq!(
            dispatch_parent_chain_meta_scans() - before,
            3,
            "a directory change re-reads the meta directory",
        );

        // The bounded memo keeps the newest keys: the existing key inserted
        // first is evicted once the bound is passed, and re-reads.
        dispatch_call_row_cache().lock().expect("the call-row memo").clear();
        dispatch_parent_chain_cache().lock().expect("the parent-chain memo").clear();
        let seeded = lookup().expect("the existing key before the bound sweep");
        assert_eq!(served_uuid(&seeded), Some("o9"));
        assert!(
            dispatch_parent_chain_cache()
                .lock()
                .expect("the parent-chain memo")
                .iter()
                .any(|entry| entry.session_id == session_id && entry.dispatch == "toolu_nested"),
            "precondition: the existing key is cached",
        );
        for at in 0..DISPATCH_PARENT_CHAIN_CACHE {
            let dispatch = format!("toolu_sweep_{at}");
            assert!(
                dispatch_call_frame(config_dir.path(), session_id, Some(directory), &dispatch)
                    .is_none(),
                "an unknown dispatch names no call frame",
            );
        }
        let cache_len = dispatch_parent_chain_cache().lock().expect("the parent-chain memo").len();
        assert!(
            cache_len <= DISPATCH_PARENT_CHAIN_CACHE,
            "the parent-chain memo stays bounded: {cache_len} > {DISPATCH_PARENT_CHAIN_CACHE}",
        );
        let before_repeat = dispatch_parent_chain_meta_scans();
        let after_bound = lookup().expect("the evicted key re-reads its frame");
        assert_eq!(
            dispatch_parent_chain_meta_scans() - before_repeat,
            1,
            "the evicted key scans the meta directory again",
        );
        assert_eq!(served_uuid(&after_bound), Some("o9"), "the evicted key serves its row");
    }

    /// **Two metas sharing one dispatch both answer.** The CLI can write two
    /// sidecar files for one dispatch; both are selected and their rows are
    /// served, not one standing in for the other.
    #[test]
    fn two_dispatch_sidecars_sharing_one_tool_use_id_both_answer() {
        let session_id = "550e8400-e29b-41d4-a716-446655440009";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        for (stem, uuid, age) in [("agent-first", "f1", 600), ("agent-second", "s1", 60)] {
            fs::write(
                sidecars.join(format!("{stem}.meta.json")),
                "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
            )
            .unwrap();
            fs::write(
                sidecars.join(format!("{stem}.jsonl")),
                format!(
                    "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{uuid}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"{uuid}\"}}]}},\"uuid\":\"{uuid}\"}}\n"
                ),
            )
            .unwrap();
            set_age(&sidecars.join(format!("{stem}.meta.json")), age);
        }
        let rows = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            50,
        )
        .expect("both sidecars for the dispatch");
        let mut uuids: Vec<_> = rows.messages.iter().filter_map(served_uuid).collect();
        assert_eq!(uuids.len(), 2, "one sidecar does not stand in for the other");
        uuids.sort_unstable();
        assert_eq!(uuids, vec!["f1", "s1"]);
    }

    /// **A page ends before `before` and names the row the page below
    /// resumes at.** `before` is a bare uuid; the cursor is `u:<uuid>` of the
    /// oldest emitted row whose uuid fits the `u:<uuid>` grammar while older
    /// rows remain.
    #[test]
    fn a_dispatch_sidecar_read_before_a_uuid_serves_older_rows_with_a_cursor() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440010";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        for at in 1..=6 {
            let _ = writeln!(
                body,
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_u{at}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"row {at}\"}}]}},\"uuid\":\"u{at}\"}}"
            );
        }
        fs::write(sidecars.join("agent-abc.jsonl"), body).unwrap();

        let newest = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            2,
        )
        .expect("newest page");
        assert_eq!(
            newest.messages.iter().filter_map(served_uuid).collect::<Vec<_>>(),
            vec!["u5", "u6"],
        );
        assert_eq!(newest.cursor.as_deref(), Some("u:u5"));

        let older = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            Some("u5"),
            2,
        )
        .expect("older page");
        assert_eq!(
            older.messages.iter().filter_map(served_uuid).collect::<Vec<_>>(),
            vec!["u3", "u4"],
        );
        assert_eq!(older.cursor.as_deref(), Some("u:u3"));

        let oldest = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            Some("u3"),
            2,
        )
        .expect("oldest page");
        assert_eq!(
            oldest.messages.iter().filter_map(served_uuid).collect::<Vec<_>>(),
            vec!["u1", "u2"],
        );
        assert_eq!(oldest.cursor, None, "no rows remain below the first row");
    }

    /// **A sub-agent's refused result survives the read intact.** The
    /// errored `tool_result` keeps its `is_error` mark and the refusal's own
    /// words, under the dispatch it ran as.
    #[test]
    fn a_dispatch_sidecar_keeps_a_denied_result_mark_and_its_words() {
        let session_id = "550e8400-e29b-41d4-a716-446655440011";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-abc.jsonl"),
            "{\"type\":\"assistant\",\"agentId\":\"agent-abc\",\"message\":{\"id\":\"msg_2\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"call_refused\",\"name\":\"Bash\",\"input\":{\"command\":\"rm -rf /tmp/x\"}}]},\"uuid\":\"c1\"}\n\
             {\"type\":\"user\",\"agentId\":\"agent-abc\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"Permission to use Bash with command rm -rf /tmp/x has been denied.\",\"is_error\":true,\"tool_use_id\":\"call_refused\"}]},\"uuid\":\"c2\"}\n",
        )
        .unwrap();

        let rows = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            50,
        )
        .expect("the sidecar's rows");
        let denied = rows
            .messages
            .iter()
            .find_map(|message| match message {
                forge_primitives::Message::User { parent_tool_use_id, message, .. }
                    if parent_tool_use_id.as_deref() == Some("toolu_dispatch") =>
                {
                    message.content.iter().find_map(|block| match block {
                        forge_primitives::ContentBlock::ToolResult {
                            tool_use_id,
                            is_error,
                            content,
                            ..
                        } if tool_use_id == "call_refused" && *is_error => Some(content.clone()),
                        _ => None,
                    })
                }
                _ => None,
            })
            .expect("the refused result under its dispatch");
        assert!(
            denied.as_str().is_some_and(|words| words.contains("has been denied")),
            "the result keeps the refusal's words: {denied:?}",
        );
    }

    /// **A dispatch with no naming meta answers `None`.** No sidecar
    /// directory is the ordinary case for a session that never dispatched;
    /// an unreadable selected body answers the same rather than a partial
    /// page.
    #[test]
    fn a_dispatch_with_no_naming_meta_answers_none() {
        let session_id = "550e8400-e29b-41d4-a716-446655440012";
        let directory = "/Users/me/Projects/playground";
        let config_dir = tempfile::tempdir().unwrap();
        let dir = project_dir_for(config_dir.path(), directory);
        fs::create_dir_all(&dir).unwrap();
        write_session_jsonl(&dir, session_id, "");

        assert!(
            dispatch_sidecar_rows(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                None,
                50,
            )
            .is_none(),
            "no subagents directory names no dispatch",
        );

        let sidecars = dir.join(session_id).join("subagents");
        fs::create_dir_all(&sidecars).unwrap();
        fs::write(
            sidecars.join("agent-missing.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        assert!(
            dispatch_sidecar_rows(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                None,
                50,
            )
            .is_none(),
            "a meta whose selected body is missing makes the read unavailable",
        );
    }

    /// **An unrelated dispatch's sidecar answers `None`.** The lookup is by
    /// `toolUseId`, so a sidecar for another dispatch - and its child -
    /// never stands in for the requested one.
    #[test]
    fn an_unrelated_meta_with_a_missing_body_does_not_break_the_requested_read() {
        let session_id = "550e8400-e29b-41d4-a716-446655440013";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        // An unrelated meta whose body is missing, and a child of it: the
        // requested dispatch must neither read them nor fail on them.
        fs::write(
            sidecars.join("agent-other.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_other\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-child.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_child\",\"parentAgentId\":\"other\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-dispatch.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-dispatch.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_d1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"requested\"}]},\"uuid\":\"d1\"}\n",
        )
        .unwrap();

        let rows = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            50,
        )
        .expect("the requested dispatch's read succeeds beside the unrelated meta");
        let uuids: Vec<_> = rows.messages.iter().filter_map(served_uuid).collect();
        assert_eq!(uuids, vec!["d1"], "only the requested dispatch's rows answer");
    }

    /// **The backward read walks past its first window.** A sidecar larger
    /// than the step opens at its tail and grows backward while the page is
    /// still short, so a page larger than the newest window still reaches
    /// the rows before it.
    #[test]
    fn a_dispatch_sidecar_read_grows_past_the_newest_window() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440014";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-big.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        let rows = 13_000;
        for at in 0..rows {
            let _ = writeln!(
                body,
                "{{\"type\":\"user\",\"isSidechain\":true,\"message\":{{\"role\":\"user\",\"content\":\"x\"}},\"uuid\":\"w{at}\"}}"
            );
        }
        assert!(
            u64::try_from(body.len()).unwrap() > SPAN_STEP_BYTES,
            "the fixture must span more than one read window",
        );
        fs::write(sidecars.join("agent-big.jsonl"), body).unwrap();

        let read = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            rows,
        )
        .expect("the whole sidecar");
        assert_eq!(read.messages.len(), rows);
        assert_eq!(served_uuid(&read.messages[0]), Some("w0"));
        assert_eq!(served_uuid(&read.messages[rows - 1]), Some("w12999"));
        assert_eq!(read.cursor, None);
    }

    /// **The read prepends the dispatch's own Task/Agent call frame from the
    /// main transcript**, once per page that carries rows, and keeps it out
    /// of the cursor arithmetic. An earlier-page ask at the sidecar's start
    /// carries no frames at all.
    #[test]
    fn a_dispatch_sidecar_read_prepends_the_call_frame_from_the_transcript() {
        let session_id = "550e8400-e29b-41d4-a716-446655440015";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        let project = project_dir_for(config_dir.path(), directory);
        write_session_jsonl(
            &project,
            session_id,
            "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_call\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_dispatch\",\"name\":\"Agent\",\"input\":{\"prompt\":\"explore\"}}]},\"uuid\":\"a1\",\"session_id\":\"s1\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"main\"},\"uuid\":\"a2\",\"session_id\":\"s1\"}\n",
        );
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-abc.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_u1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"one\"}]},\"uuid\":\"u1\"}\n\
             {\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_u2\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"two\"}]},\"uuid\":\"u2\"}\n",
        )
        .unwrap();

        let newest = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            1,
        )
        .expect("the newest page");
        assert_eq!(newest.own_count, 1, "the own call frame leads the page");
        let uuids: Vec<_> = newest.messages.iter().filter_map(served_uuid).collect();
        assert_eq!(uuids, vec!["a1", "u2"], "own call frame first, then the sidecar page");
        assert_eq!(newest.cursor.as_deref(), Some("u:u2"), "the cursor names a sidecar row");

        let older = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            Some("u2"),
            1,
        )
        .expect("the older page");
        assert_eq!(older.own_count, 1);
        let uuids: Vec<_> = older.messages.iter().filter_map(served_uuid).collect();
        assert_eq!(uuids, vec!["a1", "u1"], "the own frame rides the older page too");
        assert_eq!(older.cursor, None, "no sidecar row remains below");

        let exhausted = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            Some("u1"),
            1,
        )
        .expect("the empty tail above the sidecar's start");
        assert_eq!(exhausted.own_count, 0);
        assert!(
            exhausted.messages.is_empty(),
            "an earlier-page ask at the sidecar's start carries no frames",
        );
        assert_eq!(exhausted.cursor, None);
    }

    /// **A repeated sidecar page re-reads its dispatch call row from the
    /// bounded memo** rather than walking the main transcript again, and a
    /// moved file version misses the memo and reads fresh.
    #[test]
    fn a_repeated_dispatch_call_row_read_hits_the_bounded_memo() {
        let session_id = "550e8400-e29b-41d4-a716-446655440018";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        let project = project_dir_for(config_dir.path(), directory);
        let transcript = project.join(format!("{session_id}.jsonl"));
        write_session_jsonl(
            &project,
            session_id,
            "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_call\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_dispatch\",\"name\":\"Agent\",\"input\":{\"prompt\":\"explore\"}}]},\"uuid\":\"a1\",\"session_id\":\"s1\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"main\"},\"uuid\":\"a2\",\"session_id\":\"s1\"}\n",
        );
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-abc.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_u1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"one\"}]},\"uuid\":\"u1\"}\n\
             {\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"msg_u2\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"two\"}]},\"uuid\":\"u2\"}\n",
        )
        .unwrap();
        let read = |before: Option<&str>| {
            dispatch_sidecar_rows(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                before,
                1,
            )
            .expect("the sidecar page")
        };
        let first = read(None);
        assert_eq!(served_uuid(&first.messages[0]), Some("a1"), "the call row opens the page");
        let original = fs::metadata(&transcript).unwrap();
        let original_modified = original.modified().unwrap();
        // Same byte length, different call uuid, same mtime: the key the memo
        // holds has not moved, so the repeated page answers from it.
        let swapped =
            fs::read_to_string(&transcript).unwrap().replace("\"uuid\":\"a1\"", "\"uuid\":\"a9\"");
        assert_eq!(
            swapped.len(),
            usize::try_from(original.len()).expect("the length fits"),
            "precondition: same length",
        );
        fs::write(&transcript, &swapped).unwrap();
        let handle = fs::OpenOptions::new().write(true).open(&transcript).unwrap();
        handle.set_modified(original_modified).unwrap();
        let unchanged = fs::metadata(&transcript).unwrap();
        assert_eq!(unchanged.len(), original.len(), "precondition: the length still matches");
        assert_eq!(
            unchanged.modified().unwrap(),
            original_modified,
            "precondition: the mtime was restored",
        );
        let cached = read(None);
        assert_eq!(
            served_uuid(&cached.messages[0]),
            Some("a1"),
            "a repeated page over the same file version answers from the memo",
        );
        // A newer mtime misses the memo and reads the rewritten row.
        handle.set_modified(original_modified + std::time::Duration::from_secs(1)).unwrap();
        let fresh = read(None);
        assert_eq!(
            served_uuid(&fresh.messages[0]),
            Some("a9"),
            "a moved mtime misses the memo and reads the call row fresh",
        );

        // **The memo is bounded to DISPATCH_CALL_ROW_CACHE entries.** More
        // than 64 distinct path/dispatch keys evict the oldest, so a later
        // read for it scans the changed file rather than answering stale.
        dispatch_call_row_cache().lock().expect("the memo").clear();
        let current = fs::metadata(&transcript).unwrap();
        let current_modified = current.modified().unwrap();
        let oldest = dispatch_call_row(&transcript, "s-bound", "toolu_dispatch")
            .expect("the call row is found");
        assert_eq!(served_uuid(&oldest), Some("a9"), "precondition: the oldest key is cached");
        for at in 0..DISPATCH_CALL_ROW_CACHE {
            let _ = dispatch_call_row(&transcript, "s-bound", &format!("absent-{at}"));
        }
        assert!(
            dispatch_call_row_cache().lock().expect("the memo").len() <= DISPATCH_CALL_ROW_CACHE,
            "the memo holds at most DISPATCH_CALL_ROW_CACHE entries",
        );
        let swapped =
            fs::read_to_string(&transcript).unwrap().replace("\"uuid\":\"a9\"", "\"uuid\":\"a8\"");
        assert_eq!(
            swapped.len(),
            usize::try_from(current.len()).expect("the length fits"),
            "precondition: same length",
        );
        fs::write(&transcript, &swapped).unwrap();
        let handle = fs::OpenOptions::new().write(true).open(&transcript).unwrap();
        handle.set_modified(current_modified).unwrap();
        let missed = dispatch_call_row(&transcript, "s-bound", "toolu_dispatch")
            .expect("the call row is found again");
        assert_eq!(
            served_uuid(&missed),
            Some("a8"),
            "the oldest key of more than 64 distinct keys misses the bounded memo",
        );
    }

    /// **A cursor is minted only from a grammar-valid uuid**, so a
    /// `queue-remove-...` identity carrying `:` or `.` is skipped and the
    /// oldest valid served row names the page below.
    #[test]
    fn a_dispatch_sidecar_cursor_skips_an_ungrammatical_uuid() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440016";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        for uuid in ["x0", "queue-remove-1:2", "u2", "u3", "u4"] {
            let _ = writeln!(
                body,
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{uuid}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"row {uuid}\"}}]}},\"uuid\":\"{uuid}\"}}"
            );
        }
        fs::write(sidecars.join("agent-abc.jsonl"), body).unwrap();

        let page = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            4,
        )
        .expect("the newest page");
        let uuids: Vec<_> = page.messages.iter().filter_map(served_uuid).collect();
        assert_eq!(uuids, vec!["queue-remove-1:2", "u2", "u3", "u4"]);
        assert_eq!(
            page.cursor.as_deref(),
            Some("u:u2"),
            "the ungrammatical identity is skipped for the next valid served row",
        );
    }

    /// **A page never claims completion with `cursor: None` while older rows
    /// remain.** When every served row carries an ungrammatical identity the
    /// sidecar grows the page back to its start and serves the whole file, so
    /// the missing cursor is the truth.
    #[test]
    fn a_dispatch_sidecar_all_invalid_uuids_grows_back_to_a_complete_page() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440020";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        for at in 1..=3 {
            let uuid = format!("queue-remove-{at}:2");
            let _ = writeln!(
                body,
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{at}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"row {at}\"}}]}},\"uuid\":\"{uuid}\"}}"
            );
        }
        fs::write(sidecars.join("agent-abc.jsonl"), body).unwrap();

        let page = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            1,
        )
        .expect("the sidecar's complete page");
        assert_eq!(
            page.messages.len() - page.own_count,
            3,
            "the page grows back over the invalid served rows to the sidecar's start",
        );
        assert_eq!(page.cursor, None, "and then the start really is the end");
    }

    /// **A cursor is minted only from a folded row the page serves**: an
    /// undecodable row carrying the only grammar-valid uuid cannot stand in
    /// for a cursor, so the page grows back to older convertible rows rather
    /// than answering cursor `None` with older rows remaining.
    #[test]
    fn a_dispatch_sidecar_cursor_ignores_an_undecodable_row_with_a_valid_uuid() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440022";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        let _ = writeln!(
            body,
            "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_a0\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"zero\"}}]}},\"uuid\":\"a0\"}}"
        );
        let _ = writeln!(
            body,
            "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_a1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"one\"}}]}},\"uuid\":\"queue-remove-1:2\"}}"
        );
        let _ = writeln!(body, "{{\"type\":\"assistant\",\"uuid\":\"only-valid\"}}");
        let _ = writeln!(
            body,
            "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_a3\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"three\"}}]}},\"uuid\":\"queue-remove-2:3\"}}"
        );
        fs::write(sidecars.join("agent-abc.jsonl"), body).unwrap();

        let page = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            2,
        )
        .expect("the page grows back over the undecodable row");
        let uuids: Vec<_> = page.messages.iter().filter_map(served_uuid).collect();
        assert_eq!(
            uuids,
            vec!["a0", "queue-remove-1:2", "queue-remove-2:3"],
            "the page grew back to the sidecar's start instead of stopping on an unconvertible row",
        );
        assert_eq!(page.cursor, None, "and only then is the sidecar's start the end");
    }

    /// **A multi-sidecar tree reads within the aggregate byte budget.**
    /// A budget too small to admit every selected body's first window refuses
    /// rather than serving a partial tree, a budget that admits the first
    /// window but bounds growth serves a page that names its cursor, and a
    /// large budget serves the whole tree.
    #[test]
    fn a_dispatch_sidecar_tree_reads_within_the_aggregate_budget() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440023";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        for (name, dispatch, parent, prefix) in [
            ("root", "toolu_dispatch", None, "r"),
            ("child1", "toolu_child1", Some("root"), "c"),
            ("child2", "toolu_child2", Some("root"), "d"),
        ] {
            let meta = match parent {
                Some(parent) => format!(
                    "{{\"agentType\":\"Explore\",\"toolUseId\":\"{dispatch}\",\"parentAgentId\":\"{parent}\"}}"
                ),
                None => format!("{{\"agentType\":\"Explore\",\"toolUseId\":\"{dispatch}\"}}"),
            };
            fs::write(sidecars.join(format!("agent-{name}.meta.json")), meta).unwrap();
            let mut body = String::new();
            for at in 0..5 {
                let uuid = format!("{prefix}{at}");
                let line = format!(
                    "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{uuid}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}},\"uuid\":\"{uuid}\"}}",
                    "x".repeat(200),
                );
                let _ = writeln!(body, "{line}");
            }
            fs::write(sidecars.join(format!("agent-{name}.jsonl")), body).unwrap();
        }
        let refused = dispatch_sidecar_rows_with_budget(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            50,
            2500,
        );
        assert!(
            refused.is_none(),
            "a budget that cannot admit every selected body's first window refuses the read",
        );
        let whole = dispatch_sidecar_rows_with_budget(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            50,
            1_000_000,
        )
        .expect("the unbudgeted read");
        assert_eq!(
            whole.messages.len() - whole.own_count,
            15,
            "control: the tree holds fifteen rows when the budget admits them",
        );

        let big_session = "550e8400-e29b-41d4-a716-446655440026";
        let (big_config, big_sidecars) = dispatch_sidecar_fixture(big_session, directory);
        fs::write(
            big_sidecars.join("agent-big.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        let mut line_bytes: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for at in 0..1400 {
            let uuid = format!("b{at}");
            let line = format!(
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{uuid}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}},\"uuid\":\"{uuid}\"}}",
                "x".repeat(700),
            );
            line_bytes.insert(uuid, line.len() + 1);
            let _ = writeln!(body, "{line}");
        }
        assert!(
            u64::try_from(body.len()).expect("the length fits") > SPAN_STEP_BYTES,
            "precondition: the body spans more than one read window",
        );
        fs::write(big_sidecars.join("agent-big.jsonl"), body).unwrap();
        let bounded = dispatch_sidecar_rows_with_budget(
            big_config.path(),
            big_session,
            Some(directory),
            "toolu_dispatch",
            None,
            50,
            SPAN_STEP_BYTES,
        )
        .expect("a budget admitting the first window serves a bounded page");
        let served_rows = bounded.messages.len() - bounded.own_count;
        assert!(
            served_rows < 1400,
            "the spent budget bounded growth below the whole sidecar: {served_rows}",
        );
        assert!(
            bounded.cursor.is_some(),
            "unread older rows remain: the spent budget is a cut floor that names a cursor",
        );
        let served_bytes: usize = bounded
            .messages
            .iter()
            .skip(bounded.own_count)
            .filter_map(|message| served_uuid(message).and_then(|uuid| line_bytes.get(uuid)))
            .sum();
        assert!(
            served_bytes <= usize::try_from(SPAN_STEP_BYTES).expect("the budget fits"),
            "the served rows stay within the aggregate budget: {served_bytes} > {SPAN_STEP_BYTES}",
        );
    }

    /// **The public dispatch sidecar read spends the shipped aggregate
    /// budget**: nine bodies past one read window refuse under
    /// [`SIDECAR_BUDGET_BYTES`], which admits eight first windows.
    #[test]
    fn dispatch_sidecar_rows_refuses_at_the_shipped_aggregate_budget() {
        let session_id = "550e8400-e29b-41d4-a716-446655440027";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        for at in 0..9 {
            let stem = format!("agent-{at}");
            fs::write(
                sidecars.join(format!("{stem}.meta.json")),
                "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
            )
            .unwrap();
            let body = fs::File::create(sidecars.join(format!("{stem}.jsonl"))).unwrap();
            body.set_len(SPAN_STEP_BYTES + 1).unwrap();
        }
        assert!(
            dispatch_sidecar_rows(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                None,
                50,
            )
            .is_none(),
            "nine bodies past one read window exceed the shipped aggregate budget and refuse",
        );
    }

    /// **Eight sidecar bodies past one read window fit the shipped aggregate
    /// budget**: the admit side of the nine-body refusal, so a lowered budget
    /// cannot stay green here.
    #[test]
    fn a_dispatch_sidecar_read_admits_eight_first_windows_at_the_shipped_budget() {
        let session_id = "550e8400-e29b-41d4-a716-446655440028";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        for at in 0..8 {
            let stem = format!("agent-{at}");
            fs::write(
                sidecars.join(format!("{stem}.meta.json")),
                "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
            )
            .unwrap();
            let body = fs::File::create(sidecars.join(format!("{stem}.jsonl"))).unwrap();
            body.set_len(SPAN_STEP_BYTES + 1).unwrap();
        }
        assert!(
            dispatch_sidecar_rows(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                None,
                50,
            )
            .is_some(),
            "eight bodies past one read window fit the shipped aggregate budget",
        );
    }

    /// **A selected body whose first window the remaining budget cannot fund
    /// in full refuses the read.** Three bodies past one read window under two
    /// full windows and half a window refuse; two such bodies under exactly
    /// two full windows are admitted.
    #[test]
    fn a_dispatch_sidecar_tree_refuses_when_a_first_window_does_not_fit() {
        use std::fmt::Write as _;
        let directory = "/Users/me/Projects/playground";
        let write_padded = |sidecars: &Path, count: u64| {
            for at in 0..count {
                let stem = format!("agent-p{at}");
                fs::write(
                    sidecars.join(format!("{stem}.meta.json")),
                    "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
                )
                .unwrap();
                let mut body = String::new();
                for row in 0..20 {
                    let _ = writeln!(
                        body,
                        "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{at}_{row}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}},\"uuid\":\"b{at}-{row}\"}}",
                        "x".repeat(60_000),
                    );
                }
                assert!(
                    u64::try_from(body.len()).unwrap() > SPAN_STEP_BYTES,
                    "precondition: each body spans more than its first window",
                );
                fs::write(sidecars.join(format!("{stem}.jsonl")), body).unwrap();
            }
        };

        let session_id = "550e8400-e29b-41d4-a716-446655440029";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        write_padded(&sidecars, 3);
        assert!(
            dispatch_sidecar_rows_with_budget(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                None,
                50,
                2 * SPAN_STEP_BYTES + 512 * 1024,
            )
            .is_none(),
            "a third first window that does not fit the remaining budget refuses the read",
        );

        let two_session = "550e8400-e29b-41d4-a716-446655440034";
        let (two_config, two_sidecars) = dispatch_sidecar_fixture(two_session, directory);
        write_padded(&two_sidecars, 2);
        assert!(
            dispatch_sidecar_rows_with_budget(
                two_config.path(),
                two_session,
                Some(directory),
                "toolu_dispatch",
                None,
                50,
                2 * SPAN_STEP_BYTES,
            )
            .is_some(),
            "two first windows that fit the budget in full are admitted",
        );
    }

    /// **An inline child's unread frontier grows when a cursor ask lands on
    /// it.** The root holds 149 rows before the row naming the child (r149 is
    /// the 150th root row, and the child's block starts at composed index
    /// 150); the child's first window loads c11..c30 while c1..c10 stay
    /// unread. Ask 1 serves the newest page and names `u:c11`; ask 2 lands on
    /// the child's frontier and grows the child rather than serving the
    /// root's rows around the gap.
    #[test]
    fn a_dispatch_sidecar_inline_child_cursor_grows_across_its_unread_frontier() {
        let session_id = "550e8400-e29b-41d4-a716-446655440030";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, _sidecars) =
            nested_dispatch_sidecar_fixture(session_id, directory, 280, 149);

        let first = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            150,
        )
        .expect("the newest page");
        let mut expected_first: Vec<String> = (11..=30).map(|at| format!("c{at}")).collect();
        expected_first.extend((150..=279).map(|at| format!("r{at}")));
        assert_eq!(
            first.messages.iter().filter_map(served_uuid).map(str::to_owned).collect::<Vec<_>>(),
            expected_first,
            "the newest page is the child's loaded window then the root's rows above it",
        );
        assert_eq!(first.cursor.as_deref(), Some("u:c11"));

        let second = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            Some("c11"),
            150,
        )
        .expect("the page before the child's frontier");
        let mut expected_second: Vec<String> = (10..=149).map(|at| format!("r{at}")).collect();
        expected_second.extend((1..=10).map(|at| format!("c{at}")));
        assert_eq!(
            second.messages.iter().filter_map(served_uuid).map(str::to_owned).collect::<Vec<_>>(),
            expected_second,
            "the frontier grew: the page carries the root's rows and the child's unread head",
        );
        assert_eq!(second.cursor.as_deref(), Some("u:r10"));
    }

    /// **A page straddling a frontier cuts at it when growth cannot proceed.**
    /// Both first windows spend the read's aggregate budget, so the child
    /// cannot grow. The newest ask cuts its page at the frontier row (c11);
    /// the next ask lands on that frontier as its top boundary and refuses.
    #[test]
    fn a_dispatch_sidecar_page_straddling_a_frontier_cuts_at_it_when_growth_cannot_proceed() {
        let session_id = "550e8400-e29b-41d4-a716-446655440031";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) =
            nested_dispatch_sidecar_fixture(session_id, directory, 111, 100);
        let root_len = fs::metadata(sidecars.join("agent-root.jsonl")).unwrap().len();
        let budget = root_len + SPAN_STEP_BYTES;

        let cut = dispatch_sidecar_rows_with_budget(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            150,
            budget,
        )
        .expect("the page cut at the frontier");
        let mut expected: Vec<String> = (11..=30).map(|at| format!("c{at}")).collect();
        expected.extend((101..=110).map(|at| format!("r{at}")));
        assert_eq!(
            cut.messages.iter().filter_map(served_uuid).map(str::to_owned).collect::<Vec<_>>(),
            expected,
            "the page starts at the frontier row and skips the root's rows below it",
        );
        assert_eq!(cut.cursor.as_deref(), Some("u:c11"));

        assert!(
            dispatch_sidecar_rows_with_budget(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                Some("c11"),
                150,
                budget,
            )
            .is_none(),
            "the top boundary is the unread frontier and the spent budget cannot grow it",
        );
    }

    /// **A first window that parses no whole row grows before serving.** The
    /// child's one row is longer than a read window, so its first window
    /// parses nothing; the window doubles at the same end until the row is
    /// whole. The walk then serves every row of both bodies once, and the
    /// same fixture at a budget spent on the two first windows refuses.
    #[test]
    fn a_dispatch_sidecar_zero_row_first_window_grows_before_serving() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440032";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-root.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-child.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_child\",\"parentAgentId\":\"root\"}",
        )
        .unwrap();
        let mut root = String::new();
        for at in 0..160 {
            if at == 10 {
                let _ = write!(root, "{}", sidecar_naming_row_line("r10", "toolu_child"));
            } else {
                let _ = write!(root, "{}", sidecar_text_row_line(&format!("r{at}"), 0));
            }
        }
        fs::write(sidecars.join("agent-root.jsonl"), &root).unwrap();
        fs::write(sidecars.join("agent-child.jsonl"), sidecar_text_row_line("c0", 1_500_000))
            .unwrap();

        let pages = walk_dispatch_sidecar_pages(config_dir.path(), session_id, directory, 150);
        let mut collected: Vec<String> =
            pages.into_iter().flat_map(|(rows, _cursor)| rows).collect();
        assert_eq!(collected.len(), 161, "the walk serves every row once");
        collected.sort();
        let mut expected: Vec<String> = (0..160).map(|at| format!("r{at}")).collect();
        expected.push("c0".to_owned());
        expected.sort();
        assert_eq!(collected, expected, "the long-row child's row is served with the root's");

        let budget = u64::try_from(root.len()).expect("the root length fits") + SPAN_STEP_BYTES;
        assert!(
            dispatch_sidecar_rows_with_budget(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                None,
                150,
                budget,
            )
            .is_none(),
            "the retry finds the spent budget and the read refuses",
        );
    }

    /// **An unplaced child grows its parent before a page is served.** The
    /// root's naming row sits in its unread head, so the child begins
    /// unplaced; the read grows the root until the naming row loads rather
    /// than serving the child's block after the roots. The newest page is the
    /// grown root's tail carrying no child row; the page below it carries
    /// r0..r5, the child block placed directly after r5, and the rest of the
    /// root. A budget spent on both first windows refuses the read outright.
    #[test]
    fn a_dispatch_sidecar_unplaced_child_grows_the_parent_before_serving() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440035";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-root.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-child.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_child\",\"parentAgentId\":\"root\"}",
        )
        .unwrap();
        let mut root = String::new();
        for at in 0..10 {
            if at == 5 {
                let _ = write!(root, "{}", sidecar_naming_row_line("r5", "toolu_child"));
            } else {
                let _ = write!(root, "{}", sidecar_text_row_line(&format!("r{at}"), 0));
            }
        }
        for at in 0..25 {
            let _ = write!(root, "{}", sidecar_text_row_line(&format!("p{at}"), 50_000));
        }
        for at in 0..180 {
            let _ = write!(root, "{}", sidecar_text_row_line(&format!("s{at}"), 0));
        }
        assert!(
            u64::try_from(root.len()).unwrap() > SPAN_STEP_BYTES,
            "precondition: the root spans more than its first window and r5 is unread there",
        );
        fs::write(sidecars.join("agent-root.jsonl"), root).unwrap();
        let mut child = String::new();
        for at in 1..=30 {
            let _ = write!(child, "{}", sidecar_text_row_line(&format!("c{at}"), 50_000));
        }
        assert!(
            u64::try_from(child.len()).unwrap() > SPAN_STEP_BYTES,
            "precondition: the child spans more than its first window",
        );
        fs::write(sidecars.join("agent-child.jsonl"), child).unwrap();

        let first = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            150,
        )
        .expect("the newest page");
        let first_uuids: Vec<String> =
            first.messages.iter().filter_map(served_uuid).map(str::to_owned).collect();
        let expected_first: Vec<String> = (30..180).map(|at| format!("s{at}")).collect();
        assert_eq!(
            first_uuids, expected_first,
            "the newest page is the tail of the grown tree and carries no child row",
        );
        assert_eq!(first.cursor.as_deref(), Some("u:s30"));

        let second = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            Some("s30"),
            150,
        )
        .expect("the older page");
        let second_uuids: Vec<String> =
            second.messages.iter().filter_map(served_uuid).map(str::to_owned).collect();
        let expected_second: Vec<String> = (0..=5)
            .map(|at| format!("r{at}"))
            .chain((1..=30).map(|at| format!("c{at}")))
            .chain((6..=9).map(|at| format!("r{at}")))
            .chain((0..25).map(|at| format!("p{at}")))
            .chain((0..30).map(|at| format!("s{at}")))
            .collect();
        assert_eq!(
            second_uuids, expected_second,
            "the grown root places the child block directly after the naming row r5",
        );
        assert_eq!(second.cursor, None, "the older page reaches the tree's start");

        let mut collected = first_uuids;
        collected.extend(second_uuids);
        assert_eq!(collected.len(), 245, "the two pages serve every row once");
        collected.sort();
        let mut expected: Vec<String> = (0..10).map(|at| format!("r{at}")).collect();
        expected.extend((0..25).map(|at| format!("p{at}")));
        expected.extend((0..180).map(|at| format!("s{at}")));
        expected.extend((1..=30).map(|at| format!("c{at}")));
        expected.sort();
        assert_eq!(collected, expected);

        assert!(
            dispatch_sidecar_rows_with_budget(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                None,
                150,
                2 * SPAN_STEP_BYTES,
            )
            .is_none(),
            "a budget spent on both first windows refuses the read while the child is unplaced",
        );
    }

    /// **The cursor extension never steps past a frontier into its unread
    /// older rows.** The child's rows carry uuids outside the cursor grammar,
    /// so the first page's default cut names no cursor; the read grows the
    /// child across its frontier rather than stepping the page's oldest row
    /// past the frontier into its unread older rows, serves the unread head
    /// with the naming row, and names that row as the cursor. The next page
    /// reaches the root's start. A budget spent on the first windows refuses
    /// the read rather than serving the cut page without a cursor.
    #[test]
    fn a_dispatch_sidecar_cursor_extension_never_steps_below_a_frontier() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440036";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-root.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(
            sidecars.join("agent-child.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_child\",\"parentAgentId\":\"root\"}",
        )
        .unwrap();
        let mut root = String::new();
        for at in 0..10 {
            if at == 9 {
                let _ = write!(root, "{}", sidecar_naming_row_line("r9", "toolu_child"));
            } else {
                let _ = write!(root, "{}", sidecar_text_row_line(&format!("r{at}"), 0));
            }
        }
        fs::write(sidecars.join("agent-root.jsonl"), root).unwrap();
        let mut child = String::new();
        for at in 1..=30 {
            let _ = writeln!(
                child,
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{at}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}},\"uuid\":\"queue-remove-{at}:2\"}}",
                "x".repeat(50_000),
            );
        }
        assert!(
            u64::try_from(child.len()).unwrap() > SPAN_STEP_BYTES,
            "precondition: the child spans more than its first window",
        );
        fs::write(sidecars.join("agent-child.jsonl"), child).unwrap();

        let first = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            20,
        )
        .expect("the grown first page");
        let first_uuids: Vec<String> =
            first.messages.iter().filter_map(served_uuid).map(str::to_owned).collect();
        let mut expected_first = vec!["r9".to_owned()];
        expected_first.extend((1..=30).map(|at| format!("queue-remove-{at}:2")));
        assert_eq!(
            first_uuids, expected_first,
            "the read grows across the frontier and serves the child's unread head with r9",
        );
        assert_eq!(first.cursor.as_deref(), Some("u:r9"));

        let second = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            Some("r9"),
            20,
        )
        .expect("the page below the naming row");
        let second_uuids: Vec<String> =
            second.messages.iter().filter_map(served_uuid).map(str::to_owned).collect();
        assert_eq!(
            second_uuids,
            (0..=8).map(|at| format!("r{at}")).collect::<Vec<_>>(),
            "the next page reaches the root's start",
        );
        assert_eq!(second.cursor, None);
        assert_eq!(
            first_uuids.len() + second_uuids.len(),
            40,
            "the two pages serve every row once",
        );

        let root_len = fs::metadata(sidecars.join("agent-root.jsonl")).unwrap().len();
        assert!(
            dispatch_sidecar_rows_with_budget(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                None,
                20,
                root_len + SPAN_STEP_BYTES,
            )
            .is_none(),
            "the span starts on the unread frontier with no cursor-bearing row and the spent \
             budget cannot grow",
        );
    }

    /// **A long line in the middle of a body grows and is served.** One row
    /// is longer than a read window, so a window that starts inside it parses
    /// no whole row and the read doubles at the same end until the line is
    /// whole. The walk then serves every row once, the long row with its
    /// older rows.
    #[test]
    fn a_dispatch_sidecar_mid_body_long_line_is_grown_and_served() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440037";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        for at in 0..5 {
            let _ = write!(body, "{}", sidecar_text_row_line(&format!("r{at}"), 0));
        }
        let _ = write!(body, "{}", sidecar_text_row_line("h0", 2_500_000));
        for at in 6..=15 {
            let _ = write!(body, "{}", sidecar_text_row_line(&format!("r{at}"), 0));
        }
        assert!(
            u64::try_from(body.len()).unwrap() > SPAN_STEP_BYTES,
            "precondition: the body spans more than one read window",
        );
        fs::write(sidecars.join("agent-abc.jsonl"), body).unwrap();

        let pages = walk_dispatch_sidecar_pages(config_dir.path(), session_id, directory, 5);
        assert_eq!(
            pages,
            vec![
                (
                    (11..=15).map(|at| format!("r{at}")).collect::<Vec<_>>(),
                    Some("u:r11".to_owned()),
                ),
                ((6..=10).map(|at| format!("r{at}")).collect::<Vec<_>>(), Some("u:r6".to_owned()),),
                (
                    ["r1", "r2", "r3", "r4", "h0"].map(str::to_owned).to_vec(),
                    Some("u:r1".to_owned()),
                ),
                (vec!["r0".to_owned()], None),
            ],
            "the walk serves the long row with the older rows below it",
        );
        let mut collected: Vec<String> =
            pages.into_iter().flat_map(|(rows, _cursor)| rows).collect();
        assert_eq!(collected.len(), 16, "the walk serves every row once");
        collected.sort();
        let mut expected: Vec<String> = (0..5).map(|at| format!("r{at}")).collect();
        expected.push("h0".to_owned());
        expected.extend((6..=15).map(|at| format!("r{at}")));
        expected.sort();
        assert_eq!(collected, expected);
    }

    /// **The zero-row retry window is charged to the budget.** A row longer
    /// than one read window is served when the granted retry window reaches
    /// byte 0 of the body: a budget of 2 * SPAN_STEP_BYTES pays 1 MiB on
    /// admission, grants the retry only 1 MiB and refuses, while a budget of
    /// 1 MiB plus the body's length serves a row that fits the retry's first
    /// doubled window (2 MiB; as this 1.5 MB row), or 3 * SPAN_STEP_BYTES
    /// serves it; a body longer than that needs the retry's further doublings,
    /// each charged in full (1 + 2 + 4 MiB for a row between 2 and 4 MiB,
    /// inside the shipped 8 MiB budget); a full 2 MiB grant that leaves bytes
    /// before a longer row unread still refuses when the budget is spent on it
    /// (as with 3 * SPAN_STEP_BYTES).
    #[test]
    fn a_dispatch_sidecar_zero_row_retry_is_charged_to_the_budget() {
        let session_id = "550e8400-e29b-41d4-a716-446655440038";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        fs::write(sidecars.join("agent-abc.jsonl"), sidecar_text_row_line("c0", 1_500_000))
            .unwrap();
        assert!(
            dispatch_sidecar_rows_with_budget(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                None,
                50,
                2 * SPAN_STEP_BYTES,
            )
            .is_none(),
            "the retry is charged to the budget, so two windows refuse the read",
        );
        let control = dispatch_sidecar_rows_with_budget(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            50,
            3 * SPAN_STEP_BYTES,
        )
        .expect("a budget that funds the retry's full window serves the row");
        assert_eq!(control.messages.iter().filter_map(served_uuid).collect::<Vec<_>>(), vec!["c0"],);
        assert_eq!(control.cursor, None, "the whole body fits the page");
    }

    /// **A re-appended block is served once.** Two copies of the same rows
    /// share their uuids, so the copy nearest the file's end is kept and the
    /// older copy is skipped as it arrives; the walk serves each row once and
    /// terminates. The larger duplicated block serves its 25 distinct rows
    /// once.
    #[test]
    fn a_dispatch_sidecar_duplicate_block_serves_each_row_once() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440039";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let row = |uuid: &str, text: &str| {
            format!(
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{uuid}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}},\"uuid\":\"{uuid}\"}}\n"
            )
        };
        let body = [
            row("r0", "row r0"),
            row("r1", "row r1"),
            row("d1", "first-copy"),
            row("d2", "row d2"),
            row("d1", "second-copy"),
            row("d2", "row d2"),
        ]
        .concat();
        fs::write(sidecars.join("agent-abc.jsonl"), body).unwrap();

        let mut pages: Vec<(Vec<String>, Option<String>)> = Vec::new();
        let mut serialized = String::new();
        let mut before: Option<String> = None;
        loop {
            let page = dispatch_sidecar_rows(
                config_dir.path(),
                session_id,
                Some(directory),
                "toolu_dispatch",
                before.as_deref(),
                1,
            )
            .expect("every page of the walk answers");
            let cursor = page.cursor.clone();
            pages.push((
                page.messages.iter().filter_map(served_uuid).map(str::to_owned).collect(),
                cursor.clone(),
            ));
            serialized.push_str(&serde_json::to_string(&page.messages).expect("a page serializes"));
            let Some(cursor) = cursor else { break };
            let bare = cursor.strip_prefix("u:").expect("a u:<uuid> cursor");
            before = Some(bare.to_owned());
            assert!(pages.len() < 32, "the walk reaches a page with no cursor");
        }
        assert_eq!(
            pages,
            vec![
                (vec!["d2".to_owned()], Some("u:d2".to_owned())),
                (vec!["d1".to_owned()], Some("u:d1".to_owned())),
                (vec!["r1".to_owned()], Some("u:r1".to_owned())),
                (vec!["r0".to_owned()], None),
            ],
            "each row is served once, the newest copy of a repeated uuid kept",
        );
        assert!(serialized.contains("second-copy"), "the d1 page carries the second copy");
        assert!(!serialized.contains("first-copy"), "the older copy is never served");

        let bigger_session = "550e8400-e29b-41d4-a716-446655440040";
        let (bigger_config, bigger_sidecars) = dispatch_sidecar_fixture(bigger_session, directory);
        fs::write(
            bigger_sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut bigger = String::new();
        for at in 0..5 {
            let _ = write!(bigger, "{}", sidecar_text_row_line(&format!("r{at}"), 0));
        }
        for at in 1..=20 {
            let _ = write!(bigger, "{}", sidecar_text_row_line(&format!("d{at}"), 0));
        }
        for at in 1..=20 {
            let _ = write!(bigger, "{}", sidecar_text_row_line(&format!("d{at}"), 0));
        }
        fs::write(bigger_sidecars.join("agent-abc.jsonl"), bigger).unwrap();
        let bigger_pages =
            walk_dispatch_sidecar_pages(bigger_config.path(), bigger_session, directory, 10);
        let mut served: Vec<String> =
            bigger_pages.into_iter().flat_map(|(rows, _cursor)| rows).collect();
        assert_eq!(served.len(), 25, "the walk serves each of the 25 rows once");
        served.sort();
        let mut expected: Vec<String> = (0..5).map(|at| format!("r{at}")).collect();
        expected.extend((1..=20).map(|at| format!("d{at}")));
        expected.sort();
        assert_eq!(served, expected);
    }

    /// **A re-appended block straddling a read window is served once.** Two
    /// copies of 250 rows are larger than one window: the copy nearest the
    /// file's end is kept, the older copy's tail is skipped as its window
    /// arrives, and the walk serves every row once without losing or
    /// reordering any. A second body of 8 rows padded to 100,000 bytes each
    /// exercises the same straddle at `rows_wanted` 1.
    #[test]
    fn a_dispatch_sidecar_duplicate_block_across_windows_serves_each_row_once() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440041";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        for _copy in 0..2 {
            for at in 1..=250 {
                let _ = write!(body, "{}", sidecar_text_row_line(&format!("a{at}"), 3_000));
            }
        }
        assert!(
            u64::try_from(body.len()).unwrap() > SPAN_STEP_BYTES,
            "precondition: the body spans more than its first window",
        );
        fs::write(sidecars.join("agent-abc.jsonl"), body).unwrap();

        let pages = walk_dispatch_sidecar_pages(config_dir.path(), session_id, directory, 150);
        assert_eq!(pages.len(), 2, "the walk reaches the oldest page in two pages");
        let first: Vec<String> = (101..=250).map(|at| format!("a{at}")).collect();
        assert_eq!(pages[0].0, first, "page 1: the newest copy's 150 newest rows");
        assert_eq!(pages[0].1.as_deref(), Some("u:a101"));
        let second: Vec<String> = (1..=100).map(|at| format!("a{at}")).collect();
        assert_eq!(pages[1].0, second, "page 2: the newest copy's oldest 100 rows");
        assert_eq!(pages[1].1, None, "page 2 reaches the body's start");
        let mut collected: Vec<String> =
            pages.into_iter().flat_map(|(rows, _cursor)| rows).collect();
        assert_eq!(collected.len(), 250, "every row is served once");
        collected.sort();
        let mut expected: Vec<String> = (1..=250).map(|at| format!("a{at}")).collect();
        expected.sort();
        assert_eq!(collected, expected, "the walk covers both copies' rows exactly once");

        let padded_session = "550e8400-e29b-41d4-a716-446655440042";
        let (padded_config, padded_sidecars) = dispatch_sidecar_fixture(padded_session, directory);
        fs::write(
            padded_sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut padded = String::new();
        for _copy in 0..2 {
            for at in 1..=8 {
                let _ = write!(padded, "{}", sidecar_text_row_line(&format!("a{at}"), 100_000));
            }
        }
        assert!(
            u64::try_from(padded.len()).unwrap() > SPAN_STEP_BYTES,
            "precondition: the padded body spans more than its first window",
        );
        fs::write(padded_sidecars.join("agent-abc.jsonl"), padded).unwrap();
        let padded_pages =
            walk_dispatch_sidecar_pages(padded_config.path(), padded_session, directory, 1);
        let mut served: Vec<String> =
            padded_pages.into_iter().flat_map(|(rows, _cursor)| rows).collect();
        assert_eq!(served.len(), 8, "the padded walk terminates and serves each row once");
        served.sort();
        let expected: Vec<String> = (1..=8).map(|at| format!("a{at}")).collect();
        assert_eq!(served, expected);
    }

    /// **A nested tree walk serves every row exactly once.** The walk follows
    /// returned cursors through the root's rows and the child's unread head:
    /// each page is contiguous in composed order and the pages together cover
    /// the whole tree without a gap or a repeat.
    #[test]
    fn a_dispatch_sidecar_walk_serves_every_row_once_across_a_nested_tree() {
        let session_id = "550e8400-e29b-41d4-a716-446655440033";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, _sidecars) =
            nested_dispatch_sidecar_fixture(session_id, directory, 280, 149);

        let pages = walk_dispatch_sidecar_pages(config_dir.path(), session_id, directory, 150);
        assert_eq!(pages.len(), 3, "the walk takes three pages to reach the root's start");
        let mut first: Vec<String> = (11..=30).map(|at| format!("c{at}")).collect();
        first.extend((150..=279).map(|at| format!("r{at}")));
        assert_eq!(pages[0].0, first, "page 1: the child's loaded window then the root's rows");
        assert_eq!(pages[0].1.as_deref(), Some("u:c11"));
        let mut second: Vec<String> = (10..=149).map(|at| format!("r{at}")).collect();
        second.extend((1..=10).map(|at| format!("c{at}")));
        assert_eq!(pages[1].0, second, "page 2: the root's rows then the child's unread head");
        assert_eq!(pages[1].1.as_deref(), Some("u:r10"));
        assert_eq!(
            pages[2].0,
            (0..=9).map(|at| format!("r{at}")).collect::<Vec<_>>(),
            "page 3: the root's oldest rows",
        );
        assert_eq!(pages[2].1, None, "page 3 reaches the root's start");

        let mut collected: Vec<String> =
            pages.into_iter().flat_map(|(rows, _cursor)| rows).collect();
        assert_eq!(collected.len(), 310, "each row is served once");
        collected.sort();
        let mut expected: Vec<String> = (0..280).map(|at| format!("r{at}")).collect();
        expected.extend((1..=30).map(|at| format!("c{at}")));
        expected.sort();
        assert_eq!(collected, expected, "the walk covers the whole tree exactly once");
    }

    /// **A uuid-less served page grows back until it serves a row that can
    /// name the cursor**, so the walk reaches every older row.
    #[test]
    fn a_dispatch_sidecar_uuidless_page_grows_back_to_a_cursor_row() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440021";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        for uuid in ["u0", "u1"] {
            let _ = writeln!(
                body,
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_{uuid}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"row {uuid}\"}}]}},\"uuid\":\"{uuid}\"}}"
            );
        }
        for at in 2..=3 {
            let _ = writeln!(
                body,
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_x{at}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"row x{at}\"}}]}}}}"
            );
        }
        fs::write(sidecars.join("agent-abc.jsonl"), body).unwrap();

        let first = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            1,
        )
        .expect("the newest page");
        assert_eq!(
            first.cursor.as_deref(),
            Some("u:u1"),
            "the page grew back to the first grammar-valid row",
        );
        assert_eq!(
            first.messages.len() - first.own_count,
            3,
            "it carries the older valid row and the uuid-less rows above it",
        );
        let older = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            first.cursor.as_deref().map(|cursor| &cursor[2..]),
            1,
        )
        .expect("the older page");
        assert_eq!(older.cursor, None, "the walk reaches the sidecar's start");
        assert_eq!(older.messages.len() - older.own_count, 1, "and serves the one remaining row");
    }

    /// **A cursor the sidecar cannot resolve serves the newest sidecar rows**
    /// instead of answering unavailable: a wire-only store frame or an
    /// unknown uuid falls back to the newest page.
    #[test]
    fn an_unresolvable_sidecar_cursor_serves_the_newest_rows() {
        use std::fmt::Write as _;
        let session_id = "550e8400-e29b-41d4-a716-446655440017";
        let directory = "/Users/me/Projects/playground";
        let (config_dir, sidecars) = dispatch_sidecar_fixture(session_id, directory);
        fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_dispatch\"}",
        )
        .unwrap();
        let mut body = String::new();
        for at in 1..=6 {
            let _ = writeln!(
                body,
                "{{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{{\"id\":\"msg_u{at}\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{{\"type\":\"text\",\"text\":\"row {at}\"}}]}},\"uuid\":\"u{at}\"}}"
            );
        }
        fs::write(sidecars.join("agent-abc.jsonl"), body).unwrap();

        let newest = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            None,
            2,
        )
        .expect("the newest page");
        let fallback = dispatch_sidecar_rows(
            config_dir.path(),
            session_id,
            Some(directory),
            "toolu_dispatch",
            Some("wire-only-store-frame"),
            2,
        )
        .expect("an unresolvable cursor serves the newest rows rather than none");
        assert_eq!(
            fallback.messages.iter().filter_map(served_uuid).collect::<Vec<_>>(),
            newest.messages.iter().filter_map(served_uuid).collect::<Vec<_>>(),
            "the fallback page is the newest page",
        );
        assert_eq!(fallback.cursor, newest.cursor, "and its cursor matches");
    }

    /// A resumed git thread anchors its history read at the worktree run
    /// dir (`claude --resume` receives that cwd via `thread_tag_dir`), so
    /// the JSONL is read from the worktree project key, not the repo-root
    /// key. The same session id under the repo-root key is invisible -
    /// which is why the resume-map must pick a worktree-scoped session.
    #[test]
    fn get_session_messages_reads_git_thread_from_worktree_key() {
        let config_dir = tempfile::tempdir().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440000";
        let repo_root = "/Users/me/Projects/playground";
        let worktree = "/Users/me/Projects/playground/.claude/worktrees/gpt-tutor";

        let worktree_dir = project_dir_for(config_dir.path(), worktree);
        fs::create_dir_all(&worktree_dir).unwrap();
        write_session_jsonl(
            &worktree_dir,
            session_id,
            "{\"type\":\"user\",\"message\":{\"content\":\"hello from the worktree\"}}\n",
        );

        let from_worktree =
            get_session_messages(config_dir.path(), session_id, Some(worktree)).messages;
        assert_eq!(from_worktree.len(), 1, "resume reads the JSONL under the worktree key");

        let from_repo_root =
            get_session_messages(config_dir.path(), session_id, Some(repo_root)).messages;
        assert!(
            from_repo_root.is_empty(),
            "the same session id under the repo-root key is not where a git thread reads",
        );
    }

    /// A transcript of `rows` plain turns, each a user row carrying its own
    /// number and a uuid a caller can anchor on.
    fn a_transcript(rows: usize) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for at in 0..rows {
            let _ = writeln!(
                out,
                "{{\"type\":\"user\",\"uuid\":\"u{at}\",\"session_id\":\"s1\",\
                 \"message\":{{\"role\":\"user\",\"content\":\"turn {at}\"}}}}"
            );
        }
        out
    }

    /// An anchor on a row the file carries, without a byte: what a caller
    /// holding the row but not its position reads by.
    fn anchored(row: &str) -> forge_primitives::TranscriptAnchor {
        forge_primitives::TranscriptAnchor { row: row.to_owned(), offset: None }
    }

    /// The words a frame carries, for a span whose rows are its turns' names.
    fn said(message: &forge_primitives::Message) -> String {
        let forge_primitives::Message::User { message, .. } = message else {
            return String::new();
        };
        message
            .content
            .iter()
            .find_map(|block| match block {
                forge_primitives::ContentBlock::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// The read's rows, in the words the file wrote them with.
    fn words(span: &forge_primitives::TranscriptSpan) -> Vec<String> {
        span.messages.iter().map(said).collect()
    }

    /// **A page reads the rows just below its anchor, down to the file's
    /// start.** The anchor names the row the page above stopped at; the rows
    /// the read serves are the ones strictly older than it, and the file's own
    /// first row is where the span says the history ends.
    #[test]
    fn a_row_read_serves_the_rows_below_its_anchor() {
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";
        write_session_jsonl(&dir, session, &a_transcript(40));

        let span = read_rows(config.path(), session, Some(cwd), Some(&anchored("u30")), 100)
            .expect("the transcript has rows below the anchor");

        assert!(span.exhausted, "the read reached the file's own first row");
        assert_eq!(span.messages.len(), 30, "every row below the anchor, and none above");
        assert_eq!(span.messages.len(), span.offsets.len(), "each row with the byte it starts at");
        let expected: Vec<String> = (0..30).map(|at| format!("turn {at}")).collect();
        assert_eq!(words(&span), expected, "in conversation order");

        // A page asks for its own budget of rows and gets the NEWEST of the
        // older rows: what does not fit is left for the page below it.
        let trimmed = read_rows(config.path(), session, Some(cwd), Some(&anchored("u30")), 5)
            .expect("a span the budget trims");
        assert_eq!(
            words(&trimmed),
            (25..30).map(|at| format!("turn {at}")).collect::<Vec<_>>(),
            "the page's own rows and no more, taken nearest the anchor",
        );
        assert!(!trimmed.exhausted, "which is not the file's start");

        // And the walk's first ask, on a window that holds no row to name: the
        // file's own newest rows.
        let newest = read_rows(config.path(), session, Some(cwd), None, 5)
            .expect("the file answers with its newest rows");
        assert_eq!(
            words(&newest),
            (35..40).map(|at| format!("turn {at}")).collect::<Vec<_>>(),
            "the newest rows the session wrote",
        );
        assert!(!newest.exhausted, "with more above them");
    }

    /// **A page reads the duplicated block once too.** The paging span read is
    /// the second reader of the same file, and it serves the rows a page below
    /// the window's floor draws - which is where a re-appended block sits. Its
    /// row-level dedupe keys on the `uuid` the same way the whole-file read's
    /// does.
    #[test]
    fn a_row_read_reads_a_duplicated_block_once() {
        use std::fmt::Write as _;
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";
        let mut body = a_transcript(6);
        // A later run's session-state rows, then the re-appended tail block:
        // u3..u5 written a second time under their original uuids.
        let _ = writeln!(body, "{{\"type\":\"last-prompt\",\"uuid\":\"lp1\"}}");
        for at in 3..6 {
            let _ = writeln!(
                body,
                "{{\"type\":\"user\",\"uuid\":\"u{at}\",\"slug\":\"s\",\"session_id\":\"s1\",\
                 \"message\":{{\"role\":\"user\",\"content\":\"turn {at}\"}}}}"
            );
        }
        write_session_jsonl(&dir, session, &body);

        let span = read_rows(config.path(), session, Some(cwd), None, 100)
            .expect("the transcript answers with its rows");
        assert_eq!(
            ids(&span),
            ["u0", "u1", "u2", "u3", "u4", "u5"],
            "the newest rows, the duplicated tail block among them only once",
        );
    }

    /// **A chained read seeks where a locating read searches.** Given the byte
    /// its anchor row starts at, the read takes the window ending there; given
    /// only the id, it has to find the row, which a window too small to reach
    /// it cannot do - and the walk's first page is the one that pays for the
    /// search.
    #[test]
    fn a_row_read_seeks_when_its_anchor_carries_a_byte() {
        // A cap of a couple of hundred bytes: two rows or so, which is not
        // where an anchor twenty rows back is.
        const SMALL: u64 = 200;
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";
        write_session_jsonl(&dir, session, &a_transcript(40));

        let located = read_rows(config.path(), session, Some(cwd), Some(&anchored("u30")), 100)
            .expect("the first read locates the anchor");
        let oldest = located.offsets.first().copied().expect("the span's oldest row byte");
        let oldest_row = said(located.messages.first().expect("a first"));
        assert_eq!(oldest_row, "turn 0", "precondition: the span ran to the file's first row");

        // The page below the span's own start: the next read is handed that
        // row's byte, and reads below it - which is nothing, because the span
        // held the file's start.
        let resume =
            forge_primitives::TranscriptAnchor { row: "u0".to_owned(), offset: Some(oldest) };
        let chained =
            read_rows_with(config.path(), session, Some(cwd), Some(&resume), 100, SMALL, SMALL)
                .expect("the resumed read seeks to the row's byte");
        assert!(chained.messages.is_empty(), "nothing sits below the file's first row");
        assert!(chained.exhausted, "and the read says so");

        // The same anchor without its byte cannot be reached inside the cap:
        // the search starts at the file's end and this cap does not reach
        // twenty rows back, so the read answers nothing rather than a page it
        // cannot vouch for.
        assert!(
            read_rows_with(
                config.path(),
                session,
                Some(cwd),
                Some(&anchored("u0")),
                100,
                SMALL,
                SMALL,
            )
            .is_none(),
            "a locating read whose window cannot reach its anchor answers nothing",
        );

        // And a chained read with a byte serves the rows just below it with no
        // search at all: under the same unreachably small cap, the read seeks
        // rather than searches and answers a short page with a cursor instead
        // of nothing.
        let chained = read_rows_with(
            config.path(),
            session,
            Some(cwd),
            Some(&forge_primitives::TranscriptAnchor {
                row: "u20".to_owned(),
                offset: located.offsets.get(20).copied(),
            }),
            100,
            SMALL,
            SMALL,
        )
        .expect("the chained read seeks to the row's byte");
        assert!(!chained.messages.is_empty(), "and answers the rows the byte reaches");
        assert_eq!(
            said(chained.messages.last().expect("a last")),
            "turn 19",
            "the newest row below the anchor",
        );
        assert!(!chained.exhausted, "with the file's start still above it");
    }

    /// A transcript of `pairs` tool calls, each an assistant row calling and
    /// the user row carrying its result.
    fn a_called_transcript(pairs: usize) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for at in 0..pairs {
            let _ = writeln!(
                out,
                "{{\"type\":\"assistant\",\"uuid\":\"call{at}\",\"session_id\":\"s1\",\
                 \"message\":{{\"id\":\"m{at}\",\"role\":\"assistant\",\"model\":\"claude-opus-5\",\
                 \"content\":[{{\"type\":\"tool_use\",\
                 \"id\":\"tu{at}\",\"name\":\"Bash\",\"input\":{{\"command\":\"ls\"}}}}]}}}}"
            );
            let _ = writeln!(
                out,
                "{{\"type\":\"user\",\"uuid\":\"result{at}\",\"session_id\":\"s1\",\
                 \"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\
                 \"tool_use_id\":\"tu{at}\",\"content\":\"ok\"}}]}}}}"
            );
        }
        out
    }

    /// The ids of a span's rows, for a transcript whose rows each carry one.
    fn ids(span: &forge_primitives::TranscriptSpan) -> Vec<String> {
        span.messages
            .iter()
            .map(|message| match message {
                forge_primitives::Message::Assistant { uuid: Some(uuid), .. }
                | forge_primitives::Message::User { uuid: Some(uuid), .. }
                | forge_primitives::Message::StopHookSummary { uuid, .. }
                | forge_primitives::Message::CompactBoundary { uuid, .. } => uuid.clone(),
                other => panic!("every row of this transcript carries an id: {other:?}"),
            })
            .collect()
    }

    /// **A page never opens on a result without its call.** The rows a page
    /// keeps are the newest of the older rows, so a cut can land among result
    /// rows - and those are deferred to the page below, which is cut from the
    /// call that produced them. Nothing is dropped: the result the cut stepped
    /// past is carried with its call.
    #[test]
    fn a_row_read_defers_leading_results_to_the_page_below() {
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";
        write_session_jsonl(&dir, session, &a_called_transcript(20));

        // Three rows below the anchor land mid-pair, and the cut's room reaches
        // past that: the page opens on a CALL - the leading result rows are
        // deferred - and closes on the newest pair below the anchor.
        let span = read_rows(config.path(), session, Some(cwd), Some(&anchored("call10")), 3)
            .expect("a span below the anchor");
        assert_eq!(
            ids(&span),
            vec!["call9", "result9"],
            "the page opens on the call the cut stepped back to, rather than on a result without \
             its call",
        );

        // **The walk down, page after page.** Every page opens on a call, and
        // together they serve every row below the anchor exactly once, in
        // order - the rows a cut stepped past are the page below's newest.
        let mut seen: Vec<String> = Vec::new();
        let mut anchor = Some(anchored("call10"));
        let mut pages = 0_usize;
        while let Some(at) = anchor {
            let span = read_rows(config.path(), session, Some(cwd), Some(&at), 3).expect("a page");
            let page = ids(&span);
            assert!(
                page.first().is_some_and(|id| id.starts_with("call")),
                "every page below the floor opens on a call, never on a bare result: {page:?}",
            );
            assert!(page.len() <= 3, "and carries the rows it was asked for: {page:?}");
            seen.extend(page.clone());
            pages += 1;
            assert!(pages < 40, "the walk reaches the file's first row");
            anchor = (!span.exhausted).then(|| forge_primitives::TranscriptAnchor {
                row: page[0].clone(),
                offset: span.offsets.first().copied(),
            });
        }
        let expected: Vec<String> =
            (0..10).rev().flat_map(|at| [format!("call{at}"), format!("result{at}")]).collect();
        assert_eq!(
            seen, expected,
            "the whole span below the anchor, once each, newest page first, with every result \
             served beside the call that produced it",
        );
    }

    /// **A stale byte does not answer with a stale page.** The anchor's byte
    /// is verified before it is believed: a transcript rewritten under a walk
    /// carries another row at that byte, and the read falls back to searching
    /// for the anchor by id - so both routes answer the rows the id names.
    #[test]
    fn a_row_read_falls_back_when_the_anchors_byte_moved() {
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";
        write_session_jsonl(&dir, session, &a_transcript(40));

        let located = read_rows(config.path(), session, Some(cwd), Some(&anchored("u30")), 100)
            .expect("the first read locates the anchor");
        let last = located.messages.len() - 1;
        let resume = forge_primitives::TranscriptAnchor {
            row: "u29".to_owned(),
            offset: located.offsets.get(last).copied(),
        };
        assert!(resume.offset.is_some(), "precondition: the span gave the row its byte");

        // A row prepended: every byte below it moved, so the anchored byte no
        // longer holds the row it was read for.
        let prepended = format!(
            "{{\"type\":\"user\",\"uuid\":\"u_pre\",\"session_id\":\"s1\",\
             \"message\":{{\"role\":\"user\",\"content\":\"prepended\"}}}}\n{}",
            a_transcript(40),
        );
        write_session_jsonl(&dir, session, &prepended);

        let stale = read_rows(config.path(), session, Some(cwd), Some(&resume), 100);
        let located_again =
            read_rows(config.path(), session, Some(cwd), Some(&anchored("u29")), 100);
        assert_eq!(
            stale.map(|span| words(&span)),
            located_again.map(|span| words(&span)),
            "a stale byte answers exactly as the read that never had one: the anchor's row is \
             found again by its id, so the page below it is the page below it",
        );
    }

    /// **A sub-agent's frame has no transcript row.** The file's rule drops
    /// it, and a numbering that counted it as a row would be off for every
    /// page below it: the two halves have to say the same thing.
    #[test]
    fn a_sub_agents_frame_has_no_row() {
        let row = serde_json::json!({
            "type": "user",
            "uuid": "u1",
            "parent_tool_use_id": "toolu_dispatch",
            "session_id": "s1",
            "message": {"role": "user", "content": "under a sub-agent"},
        });
        let frame: forge_primitives::Message =
            serde_json::from_value(row.clone()).expect("a frame");
        assert!(!has_a_transcript_row(&frame), "a sub-agent's frame carries no row");
        assert!(transcript_row(&row).is_none(), "and the row rule drops it, as this says it does");
    }

    /// **A stamped refusal has no transcript row either.** Stamping a
    /// refusal with the dispatch it belongs under makes it a sub-agent frame
    /// the row rule drops, so a numbering that counted it as a row would be
    /// off for every page below it.
    #[test]
    fn a_stamped_refusal_has_no_row() {
        let row = serde_json::json!({
            "type": "system",
            "subtype": "permission_denied",
            "tool_name": "Bash",
            "tool_use_id": "call_refused",
            "decision_reason_type": "subcommandResults",
            "message": "Permission to use Bash has been denied.",
            "uuid": "p1",
            "session_id": "s1",
            "parent_tool_use_id": "toolu_dispatch",
        });
        let frame: forge_primitives::Message =
            serde_json::from_value(row).expect("a stamped refusal");
        assert!(!has_a_transcript_row(&frame), "a stamped refusal carries no row");
        let unstamped: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "permission_denied",
            "tool_name": "Bash",
            "tool_use_id": "call_refused",
            "decision_reason_type": "other",
            "decision_reason": "Contains simple_expansion",
            "message": "Contains simple_expansion",
            "uuid": "p2",
            "session_id": "s1",
        }))
        .expect("a session-level refusal");
        assert!(has_a_transcript_row(&unstamped), "the session's own refusal keeps its row");
    }

    /// The one row rule's forks reach a span: a queued prompt's attachment row
    /// is hoisted into the block a view reads it as, and a boundary row is the
    /// frame it is - not skipped, and not flattened into something else.
    #[test]
    fn a_row_read_types_the_rows_the_conversion_has_forks_for() {
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";
        let body = format!(
            "{}\n{}\n{}\n{}\n{}",
            "{\"type\":\"user\",\"uuid\":\"u0\",\"session_id\":\"s1\",\
             \"message\":{\"role\":\"user\",\"content\":\"turn 0\"}}",
            "{\"type\":\"attachment\",\"uuid\":\"a1\",\"session_id\":\"s1\",\
             \"attachment\":{\"type\":\"queued_command\",\"prompt\":\"queued\",\"commandMode\":\"prompt\"}}",
            "{\"type\":\"queue-operation\",\"operation\":\"remove\",\"timestamp\":\"2026-11-03T12:00:00Z\",\
             \"sessionId\":\"s1\",\"content\":\"queued\"}",
            "{\"type\":\"system\",\"subtype\":\"compact_boundary\",\"uuid\":\"h1\",\
             \"sessionId\":\"s1\",\"compactMetadata\":{\"trigger\":\"auto\",\"preTokens\":1,\"postTokens\":1}}",
            "{\"type\":\"user\",\"uuid\":\"u2\",\"session_id\":\"s1\",\
             \"message\":{\"role\":\"user\",\"content\":\"turn 1\"}}",
        );
        write_session_jsonl(&dir, session, &body);

        let span = read_rows(config.path(), session, Some(cwd), Some(&anchored("u2")), 100)
            .expect("a span over the forks");

        assert!(span.exhausted, "every row the read kept is below the anchor");
        assert_eq!(span.messages.len(), 3, "the attachment's row is a frame, not a skip");
        assert!(
            matches!(
                &span.messages[1],
                forge_primitives::Message::User { message, .. }
                    if matches!(message.content[0], forge_primitives::ContentBlock::QueuedCommand { .. })
            ),
            "the queued command arrives as the block a view reads it as",
        );
        assert!(
            matches!(&span.messages[2], forge_primitives::Message::CompactBoundary { uuid, .. }
                if uuid == "h1"),
            "and the boundary row as the frame it is, not a skip: {:?}",
            span.messages[2],
        );
    }

    /// **Only a start reason draws the prompt.** A removal carrying any other
    /// reason did not take the prompt, so neither the removal nor the
    /// attachment it would have paired with draws a row.
    #[test]
    fn a_remove_reason_that_is_not_a_start_draws_no_prompt_row() {
        let jsonl = r#"{"type":"user","message":{"role":"user","content":"plain"},"uuid":"u1","session_id":"s1"}
{"type":"attachment","attachment":{"type":"queued_command","prompt":"cancelled words","commandMode":"prompt"},"uuid":"a1","session_id":"s1","timestamp":"2026-11-03T12:00:00Z"}
{"type":"queue-operation","operation":"remove","reason":"cancelled","timestamp":"2026-11-03T12:00:05Z","sessionId":"s1","content":"cancelled words"}
"#;
        let msgs = parse_session_messages(jsonl.as_bytes()).messages;
        assert_eq!(
            msgs.iter().map(|row| row.uuid.as_str()).collect::<Vec<_>>(),
            ["u1"],
            "the prompt a non-start removal names draws nothing",
        );
    }

    /// **The paged read holds a queued prompt until its start too.** An
    /// assistant row written between the attachment and its `remove` must
    /// come first in the served span: the page's order is the start's, and a
    /// span that served the attachment at its own byte would put the words
    /// above work the same turn wrote after the press.
    #[test]
    fn a_paged_read_serves_a_queued_prompt_at_its_remove() {
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";
        let body = format!(
            "{}\n{}\n{}\n{}\n{}",
            "{\"type\":\"user\",\"uuid\":\"u1\",\"session_id\":\"s1\",\
             \"message\":{\"role\":\"user\",\"content\":\"before\"},\
             \"timestamp\":\"2026-11-03T11:59:00Z\"}",
            "{\"type\":\"attachment\",\"uuid\":\"a1\",\"session_id\":\"s1\",\
             \"attachment\":{\"type\":\"queued_command\",\"prompt\":\"queued words\",\
             \"commandMode\":\"prompt\",\"source_uuid\":\"p1\"},\
             \"timestamp\":\"2026-11-03T12:00:00Z\"}",
            "{\"type\":\"assistant\",\"uuid\":\"as1\",\"session_id\":\"s1\",\
             \"message\":{\"id\":\"m1\",\"role\":\"assistant\",\"model\":\"claude-opus-5\",\
             \"content\":[{\"type\":\"text\",\"text\":\"working\"}]},\
             \"timestamp\":\"2026-11-03T12:00:01Z\"}",
            "{\"type\":\"queue-operation\",\"operation\":\"remove\",\
             \"reason\":\"absorbed_mid_turn\",\"timestamp\":\"2026-11-03T12:00:05Z\",\
             \"sessionId\":\"s1\",\"content\":\"queued words\"}",
            "{\"type\":\"user\",\"uuid\":\"u2\",\"session_id\":\"s1\",\
             \"message\":{\"role\":\"user\",\"content\":\"after\"},\
             \"timestamp\":\"2026-11-03T12:00:06Z\"}",
        );
        write_session_jsonl(&dir, session, &body);

        let span = read_rows(config.path(), session, Some(cwd), Some(&anchored("u2")), 100)
            .expect("a span over the queued prompt");

        assert_eq!(span.messages.len(), 3, "the page carries the rows below the anchor");
        assert!(
            matches!(&span.messages[1], forge_primitives::Message::Assistant { .. }),
            "the assistant row written between the press and the start is served first",
        );
        let forge_primitives::Message::User { uuid, timestamp, message, .. } = &span.messages[2]
        else {
            panic!("the queued prompt is a user row: {:?}", span.messages[2]);
        };
        assert!(
            uuid.as_deref().is_some_and(|id| id.starts_with("queue-remove-2026-11-03T12:00:05Z-")),
            "named by the start it was served at: {uuid:?}",
        );
        assert_eq!(
            timestamp.as_deref(),
            Some("2026-11-03T12:00:05Z"),
            "stamped at the start, not the press",
        );
        assert!(
            message.content.iter().any(|block| matches!(
                block,
                forge_primitives::ContentBlock::QueuedCommand { prompt, source_uuid, .. }
                    if prompt.as_str() == Some("queued words")
                        && source_uuid.as_deref() == Some("p1")
            )),
            "carrying the prompt's words and the id the live row pairs with: {message:?}",
        );
    }

    /// **The read is a window, not the file.** The rows are found in a tail
    /// window, and it grows only while the rows asked for are not inside it,
    /// so the transcript's older megabytes are not read for a page that lands
    /// inside the first window.
    #[test]
    fn a_row_read_grows_its_window_only_while_the_rows_are_outside_it() {
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";
        let body = a_transcript(40);
        write_session_jsonl(&dir, session, &body);
        let len = body.len() as u64;

        // A file's worth of cap, a tenth of it a step: the first window holds
        // the newest rows and not the thirty a page asked for, so the read
        // grows - and the page it answers is the one budgeted, not the window.
        let grown = read_rows_with(config.path(), session, Some(cwd), None, 30, len / 10, len)
            .expect("the read grows to hold the page");
        assert_eq!(grown.messages.len(), 30, "the page's own rows and no more");
        assert_eq!(
            said(grown.messages.first().expect("a first")),
            "turn 10",
            "taken nearest the boundary",
        );
        assert!(!grown.exhausted, "which is not the file's start");

        // And the cap is where the search stops: an anchor further from the
        // end than the cap reaches answers nothing rather than a long read.
        assert!(
            read_rows_with(
                config.path(),
                session,
                Some(cwd),
                Some(&anchored("u5")),
                100,
                len / 5,
                len / 5,
            )
            .is_none(),
            "an anchor the cap cannot reach is not answered by reading further",
        );
    }

    /// An anchor the file does not carry is a page the read cannot vouch for:
    /// the search finds no such row and the answer is nothing, which the
    /// caller draws as the end of the history.
    #[test]
    fn a_row_read_refuses_an_anchor_the_file_does_not_carry() {
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";
        write_session_jsonl(&dir, session, &a_transcript(40));

        assert!(
            read_rows(config.path(), session, Some(cwd), Some(&anchored("nowhere")), 100).is_none(),
            "an anchor the file does not carry answers nothing",
        );
    }

    /// No file for the session is no page: the read answers nothing rather
    /// than an empty span a caller could read as the end of a history.
    #[test]
    fn a_row_read_answers_nothing_without_a_transcript() {
        let config = tempfile::tempdir().unwrap();
        let cwd = "/Users/me/Projects/playground";
        let dir = project_dir_for(config.path(), cwd);
        fs::create_dir_all(&dir).unwrap();
        let session = "550e8400-e29b-41d4-a716-446655440000";

        assert!(
            read_rows(config.path(), session, Some(cwd), Some(&anchored("u1")), 100).is_none(),
            "no file for the session is no span",
        );
        write_session_jsonl(&dir, session, "");
        assert!(
            read_rows(config.path(), session, Some(cwd), None, 100).is_none(),
            "and an empty file is none either",
        );
        // **The traversal target exists**, so `None` can only come from the
        // uuid guard: a pre-guard lookup would resolve `../escape` to this
        // file and find it.
        fs::write(config.path().join("projects").join("escape.jsonl"), "{}").unwrap();
        assert!(
            read_rows(config.path(), "../escape", Some(cwd), None, 100).is_none(),
            "and an id that is not a uuid names a path this refuses rather than resolves",
        );
    }
}
