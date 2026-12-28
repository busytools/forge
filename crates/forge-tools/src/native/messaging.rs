//! The `SendMessage` and `ListAgents` tools for the session's in-process
//! subagent directory, and the pure messaging helpers the connector's
//! validation and hooks share.
//!
//! Moved from the claude-headless port's `tools/messaging.rs` and the pure
//! subset of its `messaging.rs`. The tools answer for the session's own
//! in-process subagents only: a background subagent launched with `Agent` is
//! listed and messaged here, and a finished one is resumed from its recorded
//! conversation.
//!
//! What the host supplies comes through [`MessagingHost`]: the session's
//! working directory, the auto-mode classifier gate, the session's in-process
//! subagent directory (resolution, queueing, entries, the self line) or the
//! registered probe directory seam when there is none, and the executing
//! turn's resume hooks. The module
//! supplies the tool bodies ([`send_message`], [`list_agents`]), the
//! normalised-input and validation helpers ([`coerce_send_input`],
//! [`notify_when_idle`], [`empty_message_refusal`]), the messaging types and
//! constants, the [`MessagingOutcome`] the connector maps onto its executed
//! result, and the pure helpers the connector's validation and hooks read
//! ([`row`], [`cut`], [`normalize_name`], [`is_agent_id`]). The connector
//! keeps the schema coercion, the permission gate and its classifier
//! condition, the hooks, the `ToolContext` and the engine dispatch.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::native::js::{is_js_space, js_trim};
use crate::native::wrap_tool_error;

/// The reference's sentence for a `notify_when_idle` aimed at a subagent.
pub const IDLE_UNSUPPORTED: &str = "notify_when_idle is only supported for Forge sessions on this machine in this release (not teammates, subagents, Remote Control or cloud sessions).";
/// Appended when the call carried a message that therefore was not delivered.
pub const IDLE_NOT_DELIVERED: &str = " Your message was NOT delivered; send it again without notify_when_idle if it should still go.";
/// The footer an unknown recipient's send answer carries while ListAgents is
/// advertised.
pub const USE_LIST_AGENTS: &str = "Use ListAgents to see everyone you can message.";
/// The reference's empty-listing sentence (inbox-on shape, the one the port's
/// unconditionally advertised tool stands in for).
pub const EMPTY_LISTING: &str = "No reachable agents \u{2014} no other Forge session is running on this machine right now (peer messaging itself is available; a session appears here once it is started).";

/// One reachable row: an in-process agent.
#[derive(Debug, Clone)]
pub struct AgentEntry {
    /// The agent's task id (an in-process subagent's `a` + 16 hex).
    pub id: String,
    /// The name a named subagent registered; an unnamed row prints its id.
    pub name: Option<String>,
    /// The 6-hex ref a named row prints beside its name.
    pub reference: String,
    /// The agent type, e.g. `general-purpose`.
    pub kind: String,
    pub status: String,
    pub started_at_ms: u64,
}

impl AgentEntry {
    /// The address a listing prints: `name [ref]` for a named row, the raw id
    /// for an unnamed one.
    pub fn address(&self) -> String {
        match &self.name {
            Some(name) => format!("{name} [{}]", self.reference),
            None => self.id.clone(),
        }
    }
}

/// One not-found suggestion: the listed address and the bare name.
#[derive(Debug, Clone)]
pub struct Suggestion {
    pub display: String,
    pub name: String,
}

/// What resolving a `SendMessage` recipient found: the port
/// `crate::agent_directory::Resolution`, answered by
/// [`MessagingHost::resolution`].
#[derive(Debug, Clone)]
pub enum Resolution {
    /// A running agent with a control channel.
    Live {
        /// The agent's task id.
        id: String,
        /// The address the answer prints (the registered name or the id).
        display: String,
    },
    /// A finished agent the send can resume through the turn's bridge.
    Stopped {
        /// The agent's task id.
        id: String,
        /// The address the answer prints.
        display: String,
    },
    /// No record matched; `suggestions` lists up to three close named rows.
    NotFound {
        /// The close-miss suggestions from [`closest_suggestions`].
        suggestions: Vec<Suggestion>,
    },
}

/// Why a persisted subagent could not be resumed from its transcript: the
/// port `crate::engine::turn::DiskResumeError`, answered by
/// [`MessagingHost::resume_subagent_from_disk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskResumeError {
    /// No transcript exists for the agent id.
    NoTranscript,
    /// Any other resume failure, as the rendered error string.
    Other(String),
}

/// What a directory's delivery produced.
#[derive(Debug, Clone)]
pub struct DeliverOutcome {
    pub success: bool,
    pub message: String,
    pub display: Option<String>,
    pub msg_id: Option<String>,
    /// The agent a send resumed (the reference's `resumedAgentId`).
    pub resumed_agent_id: Option<String>,
    /// The reference's `pin` object for an in-process agent target.
    pub pin: Option<Value>,
}

impl DeliverOutcome {
    pub fn failure(message: impl Into<String>) -> Self {
        Self {
            success: false,
            message: message.into(),
            display: None,
            msg_id: None,
            resumed_agent_id: None,
            pin: None,
        }
    }

    pub fn success(message: impl Into<String>) -> Self {
        Self {
            success: true,
            message: message.into(),
            display: None,
            msg_id: None,
            resumed_agent_id: None,
            pin: None,
        }
    }
}

/// What one `SendMessage` or `ListAgents` call returns. The connector maps
/// each variant onto its `Executed`; the schema coercion, the permission gate
/// and the hooks stay connector-side.
#[derive(Debug, Clone, PartialEq)]
pub enum MessagingOutcome {
    /// `send_result`: `data` is the full data object in its measured key
    /// order (`success`, `message`, then `display` on failures,
    /// `resumedAgentId`, `msg_id` and `pin`). The connector maps it to
    /// `Executed::Ok`: `tool_use_result` is `data` unchanged, while the
    /// result block is `{"type": "tool_result", "content": [{"type":
    /// "text", "text": <serde_json::to_string of send_block_data(&data)>}]}`.
    Sent {
        /// The full data object, `display` included.
        data: Value,
    },
    /// `list_agents`: the connector maps it to `Executed::Ok` with the plain
    /// string content `listing` and `tool_use_result` `{"listing": listing}`.
    Listed {
        /// The rendered listing.
        listing: String,
    },
    /// The port's `Executed::Failed { message }`: `message` is already
    /// `<tool_use_error>`-wrapped.
    Failed {
        /// The rendered failure message.
        message: String,
    },
    /// Auto mode cannot allow the call from its rules alone; the connector's
    /// classifier must review it first (the port's
    /// `Executed::NeedsClassifier`).
    NeedsClassifier,
}

/// The data object a send answer's result text carries: `data` without its
/// `display` field, in the same key order. The port's `send_result`
/// serializes this object into the block's one text block while keeping the
/// full `data` as `tool_use_result`.
pub fn send_block_data(data: &Value) -> Value {
    let mut block_data = data.clone();
    if let Value::Object(fields) = &mut block_data {
        fields.shift_remove("display");
    }
    block_data
}

/// What the moved `SendMessage` and `ListAgents` tools need from their host:
/// everything session-shaped or connector-owned the module no longer reads
/// itself. Implemented by the connector.
pub trait MessagingHost: Send + Sync {
    /// The session's working directory (port `ToolContext::cwd`), which the
    /// no-directory self line is derived from.
    fn cwd(&self) -> &Path;

    /// Whether the auto-mode classifier must review a `SendMessage` call: the
    /// port's condition `context.mode == Mode::Auto && !context.auto_allow &&
    /// !crate::auto_mode::hook_allow_bypasses_auto(context.hook_allow) &&
    /// !crate::permissions::tool_name_matches(context.rules, "SendMessage")`.
    fn send_message_needs_classifier(&self) -> bool;

    /// Whether the session carries an in-process subagent directory (port
    /// `context.session_agents().is_some()`); [`MessagingHost::resolution`]
    /// answers `None` for the same case. The listing takes its self line from
    /// the directory when one exists and from
    /// [`MessagingHost::no_directory_self_line`] otherwise.
    fn has_session_agents(&self) -> bool;

    /// Resolves a send recipient against the session's directory (port
    /// `context.session_agents().map(|agents| agents.resolve(to))`); `None`
    /// when the session carries no directory, which selects the probe seam.
    fn resolution(&self, to: &str) -> Option<Resolution>;

    /// Queues a message on a running agent (port `agents.queue_message(id,
    /// message)`); `false` when the agent is no longer running, so the send
    /// resumes it instead.
    fn queue_message(&self, id: &str, message: &str) -> bool;

    /// The directory's listed rows (port `agents.entries()`); empty when the
    /// session carries no directory.
    fn entries(&self) -> Vec<AgentEntry>;

    /// The directory's own self line (port `agents.self_line()`): `None` when
    /// the session name is not addressable.
    fn self_line(&self) -> Option<String>;

    /// The registered probe directories' section titles and entry groups,
    /// one pair per directory in registration order (port
    /// `crate::messaging::directory_titles()` zipped with
    /// `crate::messaging::directory_entries()`).
    fn directory_groups(&self) -> Vec<(&'static str, Vec<AgentEntry>)>;

    /// Delivers to the registered probe directories (port
    /// `crate::messaging::deliver(to, message)`): the unit-test seam used
    /// when the session carries no directory.
    fn deliver_probe(&self, to: &str, message: &str) -> DeliverOutcome;

    /// The `notify_when_idle` subscription answer from the registered probe
    /// directories (port `crate::messaging::subscribe(to)`).
    fn subscribe_probe(&self, to: &str) -> DeliverOutcome;

    /// The self line when the session carries no directory (port
    /// `addressable_session_name(&session_name(cwd)).map(|name|
    /// self_line(&name, &session_ref(&session_socket_path())))`).
    fn no_directory_self_line(&self, cwd: &Path) -> Option<String>;

    /// Whether the executing turn carries a monitor context to resume
    /// through (port `context.monitor.turn.is_some()`).
    fn has_turn(&self) -> bool;

    /// Resumes a stopped agent through the executing turn's bridge (port
    /// `crate::engine::turn::resume_subagent(turn, agents, agent_id, display,
    /// message, tool_use_id, None)`); the `Err` string is the port error's
    /// rendered message.
    fn resume_subagent(&self, agent_id: &str, display: &str, message: &str) -> Result<(), String>;

    /// Resumes a persisted subagent from its session transcript by agent id
    /// (port `crate::engine::turn::resume_subagent_from_disk(turn, agents,
    /// agent_id, message, tool_use_id)`).
    fn resume_subagent_from_disk(
        &self,
        agent_id: &str,
        message: &str,
    ) -> Result<(), DiskResumeError>;
}

/// `w(ms)`: the listing row's elapsed-time text.
pub fn elapsed_text(started_at_ms: u64, now_ms: u64) -> String {
    let elapsed = now_ms.saturating_sub(started_at_ms) / 1000;
    if elapsed < 60 {
        format!("{elapsed}s")
    } else if elapsed < 3600 {
        format!("{}m", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("{}h", elapsed / 3600)
    } else {
        format!("{}d", elapsed / 86_400)
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
}

/// The listing row for an agent: `  name [ref]  ·  kind  ·  status  ·
/// started 0s ago`.
pub fn row(entry: &AgentEntry) -> String {
    format!(
        "  {}  \u{b7}  {}  \u{b7}  {}  \u{b7}  started {} ago",
        entry.address(),
        entry.kind,
        entry.status,
        elapsed_text(entry.started_at_ms, now_ms()),
    )
}

/// The reference's session self line that opens a listing.
pub fn self_line(name: &str, reference: &str) -> String {
    format!(
        "This session is {name} [{reference}] \u{2014} the name other sessions use to message it (it is not listed below; a message to it would be a message to yourself)."
    )
}

/// The reference's agent-id shape: `a`, an optional `word-` segment, then 16
/// lowercase hex characters (`^a(?:\w{1,63}-)?[0-9a-f]{16}$`).
pub fn is_agent_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('a') else {
        return false;
    };
    let hex = rest.rsplit_once('-').map_or(rest, |(_, tail)| tail);
    let word_ok = rest.rsplit_once('-').is_none_or(|(word, _)| {
        (1..=63).contains(&word.chars().count())
            && word.chars().all(|character| character.is_ascii_alphanumeric() || character == '_')
    });
    word_ok
        && hex.len() == 16
        && hex
            .chars()
            .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character))
}

/// The 6-hex ref `sha256("subagent:" + agent id)[:6]`.
pub fn subagent_ref(agent_id: &str) -> String {
    sha256_hex(&format!("subagent:{agent_id}"))[..6].to_owned()
}

/// The pin object a queued send or resume reports (port
/// `SessionAgents::pin(id, display)`): the agent id, its display address and
/// its six-hex subagent ref, in that key order.
pub fn pin(id: &str, display: &str) -> Value {
    json!({"id": id, "name": display, "ref": subagent_ref(id)})
}

/// The 6-hex session ref `sha256("session:" + socket)[:6]`.
pub fn session_ref(socket: &str) -> String {
    sha256_hex(&format!("session:{socket}"))[..6].to_owned()
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let digest = Sha256::digest(text.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// `Ks`: the name a `CLAUDE_CODE_SESSION_NAME` override registers: JS trim,
/// runs of Cc/Cf/U+2028/U+2029 replaced with one space, C0/C1 removed, the
/// first 200 code points kept, trimmed again.
pub fn normalize_session_name(raw: &str) -> String {
    let trimmed = js_trim(raw);
    let mut spaced = String::with_capacity(trimmed.len());
    let mut in_separator = false;
    for character in trimmed.chars() {
        if session_name_separator(character) {
            if !in_separator {
                spaced.push(' ');
                in_separator = true;
            }
        } else {
            in_separator = false;
            spaced.push(character);
        }
    }
    let stripped: String = spaced
        .chars()
        .filter(|character| !matches!(character, '\u{0000}'..='\u{001f}' | '\u{007f}'..='\u{009f}'))
        .collect();
    let capped: String = stripped.chars().take(200).collect();
    js_trim(&capped).to_owned()
}

fn session_name_separator(character: char) -> bool {
    matches!(character, '\u{2028}' | '\u{2029}') || control_or_format(character)
}

fn control_or_format(character: char) -> bool {
    character.is_control() || is_format_character(character)
}

/// The Unicode `Cf` (format) characters: the 21 ranges the reference's
/// `\p{Cf}` class matches.
fn is_format_character(character: char) -> bool {
    matches!(
        character,
        '\u{00ad}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// The text both display formatters start from: Cc/Cf characters removed
/// except JS-whitespace ones, JS whitespace runs collapsed to one space, then
/// trimmed.
fn display_text(raw: &str) -> String {
    let kept: String = raw
        .chars()
        .filter(|character| !control_or_format(*character) || is_js_space(*character))
        .collect();
    let mut collapsed = String::with_capacity(kept.len());
    let mut in_space = false;
    for character in kept.chars() {
        if is_js_space(character) {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            in_space = false;
            collapsed.push(character);
        }
    }
    js_trim(&collapsed).to_owned()
}

/// `xJ`: the name the listing prints for a session: Cc/Cf characters removed
/// except whitespace ones, JS whitespace runs collapsed to one space, trimmed,
/// the first 200 code points, trimmed again, falling back to `untitled
/// session`.
fn listed_session_name(name: &str) -> String {
    let trimmed = display_text(name);
    let capped: String = trimmed.chars().take(200).collect();
    let trimmed_capped = js_trim(&capped);
    if trimmed_capped.is_empty() {
        "untitled session".to_owned()
    } else {
        trimmed_capped.to_owned()
    }
}

/// `zRt`: the self-line name when the listing may address it, or `None` when
/// the name is not addressable and the self line is omitted.
pub fn addressable_session_name(name: &str) -> Option<String> {
    let listed = listed_session_name(name);
    let addressable = !is_socket_shaped(&listed)
        && is_path_addressable(&listed)
        && !listed.contains('@')
        && listed != "*"
        && !is_reserved_name(&listed);
    addressable.then_some(listed)
}

/// `brt`: a name shaped like a socket or peer address (`uds:`, `bridge:`,
/// `did:`, a `.sock` path or a named pipe).
fn is_socket_shaped(name: &str) -> bool {
    let normalized = normalize_name(name);
    has_address_scheme(name)
        || has_address_scheme(&normalized)
        || is_sock_prefix(name)
        || is_sock_prefix(&normalized)
}

/// `og(e).scheme !== "other"`: the scheme forms plus the two socket shapes.
fn has_address_scheme(name: &str) -> bool {
    name.starts_with("uds:")
        || name.starts_with("bridge:")
        || name.starts_with("did:")
        || is_sock_path(name)
        || has_named_pipe_prefix(name)
}

/// `Y`: a whole `/...sock` path.
fn is_sock_path(name: &str) -> bool {
    name.starts_with('/') && name.strip_suffix(".sock").is_some() && !name.chars().any(is_js_space)
}

/// `J`: a `/...sock` prefix (no end anchor).
fn is_sock_prefix(name: &str) -> bool {
    if !name.starts_with('/') {
        return false;
    }
    let Some(at) = name.find(".sock") else {
        return false;
    };
    !name[..at + ".sock".len()].chars().any(is_js_space)
}

fn is_path_slash(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

/// `q`: the `\\?\pipe\` or `//./pipe/` named-pipe prefix.
fn has_named_pipe_prefix(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 9
        && is_path_slash(bytes[0])
        && is_path_slash(bytes[1])
        && matches!(bytes[2], b'.' | b'?')
        && is_path_slash(bytes[3])
        && bytes[4..8].eq_ignore_ascii_case(b"pipe")
        && is_path_slash(bytes[8])
}

/// `_D`: a path that is not UNC-like, or a named pipe address.
fn is_path_addressable(name: &str) -> bool {
    if !is_unc_like(name) {
        return true;
    }
    is_named_pipe(name)
}

/// `On`: `/^[\\/]{2}/` or `/^[\\/]\?\?[\\/]/`.
fn is_unc_like(name: &str) -> bool {
    let bytes = name.as_bytes();
    (bytes.len() >= 2 && is_path_slash(bytes[0]) && is_path_slash(bytes[1]))
        || (bytes.len() >= 4
            && is_path_slash(bytes[0])
            && bytes[1] == b'?'
            && bytes[2] == b'?'
            && is_path_slash(bytes[3]))
}

/// `Noe`: the reference's named-pipe parse; only its definedness is needed.
fn is_named_pipe(name: &str) -> bool {
    if !has_named_pipe_prefix(name) || (name.starts_with("\\\\?\\") && name.contains('/')) {
        return false;
    }
    let mut rest = &name[9..];
    let rest_bytes = rest.as_bytes();
    if rest_bytes.len() >= 6
        && (rest_bytes[..6].eq_ignore_ascii_case(b"local/")
            || rest_bytes[..6].eq_ignore_ascii_case(b"local\\"))
    {
        rest = &rest[6..];
    }
    !rest.is_empty()
        && !rest.contains(['/', '\\'])
        && rest != "."
        && rest != ".."
        && !rest.ends_with('.')
        && !rest.ends_with(' ')
}

/// `Dx`: the reserved names (`main`, `team-lead`, `user`, `system`) and the
/// subagent id shape, compared after `normalize_name`.
fn is_reserved_name(name: &str) -> bool {
    let normalized = normalize_name(name);
    matches!(normalized.as_str(), "main" | "team-lead" | "user" | "system")
        || is_subagent_id_shape(&normalized)
}

/// `ME`: `^a(?:[\w-]{1,63}-)?[0-9a-f]{16}$` over ASCII word characters.
fn is_subagent_id_shape(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('a') else {
        return false;
    };
    let is_hex = |text: &str| {
        text.len() == 16
            && text
                .chars()
                .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character))
    };
    if is_hex(rest) {
        return true;
    }
    let Some((word, hex)) = rest.rsplit_once('-') else {
        return false;
    };
    (1..=63).contains(&word.chars().count())
        && word.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
        && is_hex(hex)
}

/// `yr`: NFKC, every control (`\p{Cc}`) or format (`\p{Cf}`) character
/// removed unless it is whitespace, trimmed, lowercased, and whitespace runs
/// collapsed to one dash.
pub fn normalize_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let normalized: String = name.nfkc().collect();
    let mut stripped = String::with_capacity(normalized.len());
    for character in normalized.chars() {
        if !control_or_format(character) || is_js_space(character) {
            stripped.push(character);
        }
    }
    let mut out = String::with_capacity(stripped.len());
    let mut pending_space = false;
    for character in stripped.trim_matches(is_js_space).to_lowercase().chars() {
        if is_js_space(character) {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push('-');
            pending_space = false;
        }
        out.push(character);
    }
    out
}

/// Splits `name [ref]` as the reference's `H$` does:
/// `ce = /^(.*\S)\s*\[([0-9a-f]{6,12})\]$/` over the trimmed input. The ref
/// is lowercase hex only (an uppercase ref is a bare name), whitespace before
/// the bracket is optional (`beta[53b25b]` is name plus ref), and the name
/// ends at its last non-space character.
pub fn split_address(to: &str) -> (String, Option<String>) {
    // JS `trim` (which takes U+FEFF and the line terminators), and `.`
    // without the `s` flag never crosses a line terminator, so a name
    // holding one cannot match at all and stays part of the bare address.
    let trimmed = to.trim_matches(is_js_space);
    if let Some(body) = trimmed.strip_suffix(']')
        && let Some(open) = body.rfind('[')
    {
        let reference = &body[open + 1..];
        let before = &body[..open];
        let name = before.trim_end_matches(is_js_space);
        let line_terminator =
            |character: char| matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}');
        let lowercase_hex = |text: &str| {
            text.chars()
                .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character))
        };
        if !name.is_empty()
            && !name.chars().any(line_terminator)
            && (6..=12).contains(&reference.len())
            && lowercase_hex(reference)
        {
            return (name.to_owned(), Some(reference.to_owned()));
        }
    }
    (trimmed.to_owned(), None)
}

/// The reference's `Tbe`: up to three named entries within edit distance 2
/// (and a length delta of at most 2) of the typed name. Unnamed rows carry no
/// suggestion (measured: a misspelled agent id suggests nothing).
pub fn closest_suggestions(entries: &[AgentEntry], typed: &str) -> Vec<Suggestion> {
    let typed = normalize_name(typed);
    let mut candidates: Vec<(String, String)> = Vec::new(); // (display, compared name)
    for entry in entries {
        let Some(name) = &entry.name else {
            continue;
        };
        candidates.push((entry.address(), normalize_name(name)));
    }
    let mut seen = std::collections::HashSet::new();
    let mut scored: Vec<(usize, String)> = Vec::new();
    for (display, name) in candidates {
        if !seen.insert(display.clone()) {
            continue;
        }
        if name.chars().count().abs_diff(typed.chars().count()) > 2 {
            continue;
        }
        let distance = edit_distance(&typed, &name);
        if distance <= 2 {
            scored.push((distance, display));
        }
    }
    scored.sort_by_key(|(distance, _)| *distance);
    scored
        .into_iter()
        .take(3)
        .map(|(_, display)| {
            let name = display
                .rsplit_once(" [")
                .map_or_else(|| display.clone(), |(name, _)| name.to_owned());
            Suggestion { display, name }
        })
        .collect()
}

/// The Levenshtein distance over characters.
pub fn edit_distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0usize; right.len() + 1];
    for (row, left_char) in left.chars().enumerate() {
        current[0] = row + 1;
        for (column, right_char) in right.iter().enumerate() {
            let substitution = previous[column] + usize::from(left_char != *right_char);
            current[column + 1] =
                substitution.min(previous[column + 1] + 1).min(current[column] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

/// The not-found answer for a recipient no directory owns, with up to three
/// suggestions.
pub fn not_found(to: &str, suggestions: &[Suggestion]) -> DeliverOutcome {
    let hint = if suggestions.is_empty() {
        String::new()
    } else {
        format!(
            " Did you mean: {}?",
            suggestions
                .iter()
                .map(|suggestion| suggestion.display.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let display_hint = if suggestions.is_empty() {
        String::new()
    } else {
        format!(
            " Did you mean: {}?",
            suggestions
                .iter()
                .map(|suggestion| suggestion.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    DeliverOutcome {
        success: false,
        message: format!("No agent named '{to}' is reachable.{hint}\n{USE_LIST_AGENTS}"),
        display: Some(format!(
            "Not sent \u{2014} no agent named '{to}' is reachable.{display_hint}"
        )),
        msg_id: None,
        resumed_agent_id: None,
        pin: None,
    }
}

/// `Er`: the first `columns - 1` characters plus an ellipsis.
pub fn cut(text: &str, columns: usize) -> String {
    if text.chars().count() <= columns {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(columns.saturating_sub(1)).collect();
    cut.push('\u{2026}');
    cut
}

/// The send's normalised input: the reference's `coerceInput` folds the plain
/// string into a structured message and keeps both spellings.
pub fn coerce_send_input(input: &Value) -> Value {
    let Value::Object(fields) = input else {
        return input.clone();
    };
    let Some(to) = fields.get("to").and_then(Value::as_str).map(str::to_owned) else {
        return input.clone();
    };
    let mut ordered = Map::new();
    ordered.insert("to".to_owned(), json!(to));
    if let Some(message) = fields.get("message") {
        ordered.insert("message".to_owned(), message.clone());
    }
    if let Some(summary) = fields.get("summary") {
        ordered.insert("summary".to_owned(), summary.clone());
    }
    if let Some(notify) = fields.get("notify_when_idle") {
        ordered.insert("notify_when_idle".to_owned(), notify.clone());
    }
    match fields.get("message") {
        Some(Value::String(message)) => {
            ordered.insert("type".to_owned(), json!("message"));
            ordered.insert("recipient".to_owned(), json!(to));
            // The coerced content is the message's first 50 columns.
            ordered.insert("content".to_owned(), json!(cut(message, 50)));
        }
        Some(Value::Object(message)) => {
            for key in ["type", "content", "request_id", "approve", "reason"] {
                if let Some(value) = message.get(key) {
                    ordered.insert(key.to_owned(), value.clone());
                }
            }
        }
        None => {
            // A pure subscription still coerces to an empty message.
            ordered.insert("type".to_owned(), json!("message"));
            ordered.insert("recipient".to_owned(), json!(to));
            ordered.insert("content".to_owned(), json!(""));
        }
        Some(_) => {}
    }
    Value::Object(ordered)
}

/// The reference's `me`: `notify_when_idle` holds and is true after the
/// exact string-boolean coercion (`jU`).
pub fn notify_when_idle(input: &Value) -> bool {
    match input.get("notify_when_idle") {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => text == "true",
        _ => false,
    }
}

/// The reference's SendMessage `validateInput` emptiness refusal: an absent
/// or blank message is refused unless the call is a pure idle subscription.
/// Shared by the pre-hook check and the tool body.
pub fn empty_message_refusal(input: &Value) -> Option<&'static str> {
    let message = input.get("message").and_then(Value::as_str).unwrap_or_default();
    (js_trim(message).is_empty() && !notify_when_idle(input)).then_some("message must not be empty")
}

fn tool_error(message: &str) -> MessagingOutcome {
    MessagingOutcome::Failed { message: wrap_tool_error(message) }
}

/// The data object a send reports, in the reference's key order: `success`,
/// `message`, then `display` (failures), `resumedAgentId`, `msg_id` and
/// `pin`. The result text omits `display` (see [`send_block_data`]);
/// `tool_use_result` keeps it.
fn send_result(data: Value) -> MessagingOutcome {
    MessagingOutcome::Sent { data }
}

fn failure(message: impl Into<String>) -> Value {
    json!({"success": false, "message": message.into()})
}

/// The outcome as the reference's result object: keys in the measured order.
fn outcome_data(outcome: DeliverOutcome) -> Value {
    let mut map = Map::new();
    map.insert("success".to_owned(), json!(outcome.success));
    map.insert("message".to_owned(), json!(outcome.message));
    if let Some(display) = outcome.display {
        map.insert("display".to_owned(), json!(display));
    }
    if let Some(resumed_agent_id) = outcome.resumed_agent_id {
        map.insert("resumedAgentId".to_owned(), json!(resumed_agent_id));
    }
    if let Some(msg_id) = outcome.msg_id {
        map.insert("msg_id".to_owned(), json!(msg_id));
    }
    if let Some(pin) = outcome.pin {
        map.insert("pin".to_owned(), pin);
    }
    Value::Object(map)
}

/// The seven-character id prefix (or the name itself) the resume ack prints.
fn resume_display(display: &str) -> String {
    if is_agent_id(display) { display.chars().take(7).collect() } else { display.to_owned() }
}

/// The measured refusal when an agent id names no transcript this session
/// can resume from.
fn no_transcript_failure(agent_id: &str) -> DeliverOutcome {
    DeliverOutcome::failure(format!(
        "Agent \"{agent_id}\" could not be resumed: No transcript found for agent ID: {agent_id}. If you read this id in a message from another Forge process (e.g. the lead's subagent, seen from a teammate pane), it never ran in this session \u{2014} reply through \"team-lead\" or the session that sent it instead of the raw id."
    ))
}

/// Resumes a persisted subagent from its session transcript by agent id. The
/// target must look like an agent id; anything else falls through to the
/// ordinary name miss.
fn resume_from_disk(
    host: &dyn MessagingHost,
    agent_id: &str,
    message: &str,
) -> Option<DeliverOutcome> {
    if !is_agent_id(agent_id) {
        return None;
    }
    if !host.has_turn() {
        return Some(no_transcript_failure(agent_id));
    }
    match host.resume_subagent_from_disk(agent_id, message) {
        Ok(()) => {
            let mut outcome =
                DeliverOutcome::success(format!("Resuming agent {}", resume_display(agent_id)));
            outcome.resumed_agent_id = Some(agent_id.to_owned());
            outcome.pin = Some(pin(agent_id, agent_id));
            Some(outcome)
        }
        Err(DiskResumeError::NoTranscript) => Some(no_transcript_failure(agent_id)),
        Err(DiskResumeError::Other(error)) => Some(DeliverOutcome::failure(format!(
            "Agent \"{agent_id}\" could not be resumed: {error}"
        ))),
    }
}

/// Resumes a stopped subagent through the executing turn's bridge, or reports
/// why it could not be resumed.
fn resume(
    host: &dyn MessagingHost,
    agent_id: &str,
    display: &str,
    message: &str,
) -> DeliverOutcome {
    if !host.has_turn() {
        return DeliverOutcome::failure(format!(
            "Agent \"{display}\" could not be resumed: No transcript found for agent ID: {agent_id}"
        ));
    }
    match host.resume_subagent(agent_id, display, message) {
        Ok(()) => {
            let mut outcome =
                DeliverOutcome::success(format!("Resuming agent {}", resume_display(display)));
            outcome.resumed_agent_id = Some(agent_id.to_owned());
            outcome.pin = Some(pin(agent_id, display));
            outcome
        }
        Err(error) => {
            DeliverOutcome::failure(format!("Agent \"{display}\" could not be resumed: {error}"))
        }
    }
}

/// Sends the `"main"` refusal the reference answers for any 3+ prefix of
/// `main` (which addresses the main conversation itself).
fn main_refusal(to: &str) -> Option<Value> {
    let (name, reference) = split_address(to);
    let normalized = normalize_name(&name);
    if reference.is_none() && normalized.chars().count() >= 3 && "main".starts_with(&normalized) {
        return Some(failure(
            "You are the main conversation \u{2014} \"main\" addresses you. Send to a named agent instead.",
        ));
    }
    None
}

/// The reference's `notify_when_idle` refusal for a subagent target: the
/// unavailable sentence, plus the not-delivered sentence when a message rode
/// the call.
fn idle_refusal(message: &str) -> String {
    if js_trim(message).is_empty() {
        IDLE_UNSUPPORTED.to_owned()
    } else {
        format!("{IDLE_UNSUPPORTED}{IDLE_NOT_DELIVERED}")
    }
}

/// Runs a SendMessage call: the coerced-input refusals, the classifier gate,
/// the session directory answer or the probe seam, and the not-found and
/// resume paths.
pub fn send_message(host: &dyn MessagingHost, input: &Value) -> MessagingOutcome {
    let input = coerce_send_input(input);
    let to = input["to"].as_str().unwrap_or_default();
    if js_trim(to).is_empty() {
        return tool_error("to must not be empty");
    }
    if to == "*" {
        return tool_error(
            "broadcast (to: \"*\") is no longer supported \u{2014} send a message per recipient",
        );
    }
    let notify = notify_when_idle(&input);
    if let Some(refusal) = empty_message_refusal(&input) {
        return tool_error(refusal);
    }
    // Auto mode reviews the call through the classifier; a SendMessage allow
    // rule or a PreToolUse hook's allow bypasses the review, as the
    // reference's whole-tool allow does (a hook allow is funneled only when
    // the cached `tengu_virtual_knuth` gate is on).
    if host.send_message_needs_classifier() {
        return MessagingOutcome::NeedsClassifier;
    }
    let message = input["message"].as_str().unwrap_or_default().to_owned();
    if normalize_name(to) == "main" {
        return send_result(failure(
            "You are the main conversation \u{2014} \"main\" addresses you. Send to a named agent instead.",
        ));
    }
    let Some(resolution) = host.resolution(to) else {
        // The unit-test seam: global registered probe directories only.
        if let Some(refusal) = main_refusal(to) {
            let message = refusal["message"].as_str().unwrap_or_default().to_owned();
            return send_result(failure(message));
        }
        let outcome = if message.is_empty() {
            host.subscribe_probe(to)
        } else {
            host.deliver_probe(to, &message)
        };
        return send_result(outcome_data(outcome));
    };
    match resolution {
        Resolution::Live { id, display } => {
            if notify {
                return send_result(failure(idle_refusal(&message)));
            }
            if host.queue_message(&id, &message) {
                let mut outcome = DeliverOutcome::success(format!(
                    "Message queued for delivery to {display} at its next tool round."
                ));
                outcome.pin = Some(pin(&id, &display));
                return send_result(outcome_data(outcome));
            }
            // The agent settled between the resolution and the queue: resume it.
            let outcome = resume(host, &id, &display, &message);
            send_result(outcome_data(outcome))
        }
        Resolution::Stopped { id, display } => {
            if notify {
                return send_result(failure(idle_refusal(&message)));
            }
            let outcome = resume(host, &id, &display, &message);
            send_result(outcome_data(outcome))
        }
        Resolution::NotFound { suggestions } => {
            if let Some(outcome) = resume_from_disk(host, js_trim(to), &message) {
                return send_result(outcome_data(outcome));
            }
            let outcome = not_found(to, &suggestions);
            send_result(outcome_data(outcome))
        }
    }
}

/// Runs a ListAgents call: the session directory's rows, the probe
/// directories' groups, the self line and the empty-listing sentences.
pub fn list_agents(host: &dyn MessagingHost) -> MessagingOutcome {
    let has_directory = host.has_session_agents();
    let mut groups: Vec<(String, Vec<AgentEntry>)> = Vec::new();
    if has_directory {
        let entries = host.entries();
        if !entries.is_empty() {
            groups.push(("Subagents".to_owned(), entries));
        }
    }
    let directory_groups = host.directory_groups();
    for (title, entries) in directory_groups {
        if entries.is_empty() {
            continue;
        }
        groups.push((title.to_owned(), entries));
    }
    let sections: Vec<String> = groups
        .iter()
        .map(|(title, entries)| {
            let rows: Vec<String> = entries.iter().map(row).collect();
            format!("{title} ({}):\n{}", entries.len(), rows.join("\n"))
        })
        .collect();
    let self_line =
        if has_directory { host.self_line() } else { host.no_directory_self_line(host.cwd()) };
    let body = if sections.is_empty() { EMPTY_LISTING.to_owned() } else { sections.join("\n\n") };
    let listing = match self_line {
        Some(self_line) => format!("{self_line}\n\n{body}"),
        None if sections.is_empty() => "No reachable agents.".to_owned(),
        None => body,
    };
    MessagingOutcome::Listed { listing }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    #[test]
    fn names_normalise_the_way_the_registry_does() {
        assert_eq!(normalize_name("  My  Worker "), "my-worker");
    }

    #[test]
    fn the_send_message_checks_use_the_javascript_trim() {
        let host = MockMessagingHost::new();
        // U+FEFF is JavaScript whitespace, so a BOM-only recipient is empty.
        let MessagingOutcome::Failed { message } =
            send_message(&host, &json!({"to": "\u{feff}", "message": "hi"}))
        else {
            panic!("an empty recipient is refused");
        };
        assert_eq!(message, "<tool_use_error>to must not be empty</tool_use_error>");
        // NEL (U+0085) is not JavaScript whitespace: a NEL message is not
        // empty and a NEL recipient is not refused.
        assert_eq!(empty_message_refusal(&json!({"message": "\u{0085}"})), None);
        assert_eq!(
            empty_message_refusal(&json!({"message": "\u{feff}"})),
            Some("message must not be empty")
        );
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "\u{0085}", "message": "hi"}))
        else {
            panic!("a NEL recipient reaches the probe seam");
        };
        assert_eq!(data["success"], false);
        assert!(
            data["message"]
                .as_str()
                .expect("a string message")
                .starts_with("No agent named '\u{0085}'"),
            "{}",
            data["message"]
        );
        // The notify refusal treats a BOM-only message as empty and a NEL
        // message as delivered content.
        let live = MockMessagingHost::new().with_directory().with_resolution(
            "alpha",
            Resolution::Live { id: "a0123456789abcdef".to_owned(), display: "alpha".to_owned() },
        );
        let MessagingOutcome::Sent { data } = send_message(
            &live,
            &json!({"to": "alpha", "message": "\u{feff}", "notify_when_idle": true}),
        ) else {
            panic!("the refusal is a data result");
        };
        assert_eq!(data["message"], IDLE_UNSUPPORTED);
        let MessagingOutcome::Sent { data } = send_message(
            &live,
            &json!({"to": "alpha", "message": "\u{0085}", "notify_when_idle": true}),
        ) else {
            panic!("the refusal is a data result");
        };
        assert_eq!(data["message"], format!("{IDLE_UNSUPPORTED}{IDLE_NOT_DELIVERED}"));
    }

    #[test]
    fn name_normalisation_strips_cc_and_cf_after_nfkc() {
        // NFKC folds compatibility forms before the control/format strip.
        assert_eq!(normalize_name("\u{ff21}\u{ff22}\u{fb01}"), "abfi");
        // Every Cf range the reference's `\p{Cf}` class matches is dropped.
        for (first, last) in [
            ('\u{00ad}', '\u{00ad}'),
            ('\u{0600}', '\u{0605}'),
            ('\u{061c}', '\u{061c}'),
            ('\u{06dd}', '\u{06dd}'),
            ('\u{070f}', '\u{070f}'),
            ('\u{0890}', '\u{0891}'),
            ('\u{08e2}', '\u{08e2}'),
            ('\u{180e}', '\u{180e}'),
            ('\u{200b}', '\u{200f}'),
            ('\u{202a}', '\u{202e}'),
            ('\u{2060}', '\u{2064}'),
            ('\u{2066}', '\u{206f}'),
            ('\u{fff9}', '\u{fffb}'),
            ('\u{110bd}', '\u{110bd}'),
            ('\u{110cd}', '\u{110cd}'),
            ('\u{13430}', '\u{1343f}'),
            ('\u{1bca0}', '\u{1bca3}'),
            ('\u{1d173}', '\u{1d17a}'),
            ('\u{e0001}', '\u{e0001}'),
            ('\u{e0020}', '\u{e007f}'),
        ] {
            for character in [first, last] {
                assert_eq!(
                    normalize_name(&format!("a{character}b")),
                    "ab",
                    "U+{:04X}",
                    u32::from(character)
                );
            }
        }
        // U+FEFF is a Cf format character, but it is also JavaScript
        // whitespace, so the strip keeps it and the whitespace collapse turns
        // it into a separator.
        assert!(is_format_character('\u{feff}'));
        assert_eq!(normalize_name("a\u{feff}b"), "a-b");
        // Cc controls (C0, DEL and C1) drop as well.
        for control in ['\u{0000}', '\u{0007}', '\u{001f}', '\u{007f}', '\u{0085}', '\u{009f}'] {
            assert_eq!(
                normalize_name(&format!("a{control}b")),
                "ab",
                "U+{:04X}",
                u32::from(control)
            );
        }
        // A line separator (Zl) is neither Cc nor Cf and stays out of the
        // control/format class.
        assert!(is_format_character('\u{200b}'));
        assert!(!is_format_character('\u{2028}'));
        assert!(!control_or_format('\u{2028}'));
    }

    #[test]
    fn a_session_name_override_keeps_the_registered_shape() {
        assert_eq!(normalize_session_name("  spaced  "), "spaced");
        assert_eq!(normalize_session_name("a\t\r\nb"), "a b");
        assert_eq!(normalize_session_name("a\u{200b}b"), "a b");
        assert_eq!(normalize_session_name("\u{feff}name"), "name");
        assert_eq!(normalize_session_name("x".repeat(250).as_str()).len(), 200);
        assert_eq!(normalize_session_name("\u{1}\u{2}"), "");
    }

    #[test]
    fn only_addressable_session_names_print_the_self_line() {
        assert_eq!(addressable_session_name("  a  b  "), Some("a b".to_owned()));
        assert_eq!(addressable_session_name("a*b"), Some("a*b".to_owned()));
        for unaddressable in [
            "*",
            "a@b",
            "main",
            "MAIN",
            "team-lead",
            "user",
            "system",
            "/tmp/a.sock",
            "uds:/tmp/x",
            "bridge:abc",
        ] {
            assert_eq!(addressable_session_name(unaddressable), None, "{unaddressable}");
        }
    }

    #[test]
    fn addresses_split_into_a_name_and_a_ref() {
        assert_eq!(
            split_address("worker [3fa9c1]"),
            ("worker".to_owned(), Some("3fa9c1".to_owned()))
        );
        assert_eq!(split_address("worker"), ("worker".to_owned(), None));
        assert_eq!(split_address("worker [zzz]"), ("worker [zzz]".to_owned(), None));
    }

    #[test]
    fn agent_ids_match_the_reference_shape() {
        assert!(is_agent_id("a0123456789abcdef"));
        assert!(is_agent_id("ateam-0123456789abcdef"));
        assert!(!is_agent_id("0123456789abcdef0"));
        assert!(!is_agent_id("a0123456789abcdeg"));
        assert!(!is_agent_id("a0123456789abcde"));
        assert!(!is_agent_id("a0123456789abcdef01"));
        assert_eq!(subagent_ref("a0123456789abcdef").len(), 6);
    }

    #[test]
    fn the_refs_take_the_first_six_sha256_hex_characters() {
        assert_eq!(
            session_ref("/tmp/cc-socks/123.sock"),
            &sha256_hex("session:/tmp/cc-socks/123.sock")[..6]
        );
        assert_eq!(
            subagent_ref("a0123456789abcdef"),
            &sha256_hex("subagent:a0123456789abcdef")[..6]
        );
    }

    #[test]
    fn the_pin_object_keeps_the_reference_key_order() {
        let id = "a0123456789abcdef";
        let reference = subagent_ref(id);
        assert_eq!(
            serde_json::to_string(&pin(id, "alpha")).expect("the pin serialises"),
            format!("{{\"id\":\"{id}\",\"name\":\"alpha\",\"ref\":\"{reference}\"}}")
        );
    }

    #[test]
    fn not_found_answers_the_measured_sentences_with_and_without_suggestions() {
        let outcome = not_found("nope", &[]);
        assert!(!outcome.success);
        assert_eq!(
            outcome.message,
            "No agent named 'nope' is reachable.\nUse ListAgents to see everyone you can message."
        );
        assert_eq!(
            outcome.display.as_deref(),
            Some("Not sent \u{2014} no agent named 'nope' is reachable.")
        );
        let outcome = not_found(
            "alpah",
            &[Suggestion { display: "alpha [a1b2c3]".to_owned(), name: "alpha".to_owned() }],
        );
        assert_eq!(
            outcome.message,
            "No agent named 'alpah' is reachable. Did you mean: alpha [a1b2c3]?\nUse ListAgents to see everyone you can message."
        );
        assert_eq!(
            outcome.display.as_deref(),
            Some("Not sent \u{2014} no agent named 'alpah' is reachable. Did you mean: alpha?")
        );
    }

    #[test]
    fn the_cut_keeps_short_text_and_truncates_long() {
        assert_eq!(cut("short", 50), "short");
        let cut_text = cut(&"x".repeat(80), 50);
        assert_eq!(cut_text.chars().count(), 50);
        assert!(cut_text.ends_with('\u{2026}'));
        assert_eq!(edit_distance("main", "mian"), 2);
    }

    #[test]
    fn elapsed_text_switches_units_at_the_reference_boundaries() {
        assert_eq!(elapsed_text(0, 3_599_000), "59m");
        assert_eq!(elapsed_text(0, 3_600_000), "1h");
        assert_eq!(elapsed_text(0, 86_399_000), "23h");
        assert_eq!(elapsed_text(0, 86_400_000), "1d");
        assert_eq!(elapsed_text(100, 99), "0s", "a future start saturates to zero");
    }

    #[test]
    fn closest_suggestions_caps_dedupes_and_skips_unnamed_rows() {
        let entry = |id: &str, name: Option<&str>, reference: &str| AgentEntry {
            id: id.to_owned(),
            name: name.map(str::to_owned),
            reference: reference.to_owned(),
            kind: "general-purpose".to_owned(),
            status: "running".to_owned(),
            started_at_ms: u64::MAX,
        };
        let entries = vec![
            entry("a000000000000001", Some("aaaa"), "111111"),
            entry("a000000000000002", Some("aaaa"), "111111"),
            entry("a000000000000003", Some("aaab"), "222222"),
            entry("a000000000000004", Some("aaac"), "333333"),
            entry("a000000000000005", Some("aaad"), "444444"),
            entry("a000000000000006", None, "555555"),
        ];
        let suggestions = closest_suggestions(&entries, "aaaa");
        assert_eq!(
            suggestions.iter().map(|suggestion| suggestion.display.as_str()).collect::<Vec<_>>(),
            vec!["aaaa [111111]", "aaab [222222]", "aaac [333333]"],
            "distance sorts, a repeated display suggests once and the list caps at three"
        );
        assert_eq!(suggestions[0].name, "aaaa");
    }

    #[test]
    fn send_block_data_passes_a_non_object_through_unchanged() {
        assert_eq!(send_block_data(&json!([1, 2])), json!([1, 2]));
        assert_eq!(send_block_data(&json!("text")), json!("text"));
        assert_eq!(send_block_data(&json!(null)), json!(null));
    }

    /// A configurable host: each session-shaped answer the tools read is a
    /// field, and the queue and resume calls are recorded.
    struct MockMessagingHost {
        cwd: PathBuf,
        needs_classifier: bool,
        directory: bool,
        resolutions: Vec<(String, Resolution)>,
        session_entries: Vec<AgentEntry>,
        queue_accepts: bool,
        session_self_line: Option<String>,
        directory_groups: Vec<(&'static str, Vec<AgentEntry>)>,
        probe_delivery: Option<DeliverOutcome>,
        probe_subscription: Option<DeliverOutcome>,
        no_directory_self_line: Option<String>,
        has_turn: bool,
        resume_result: Result<(), String>,
        disk_resume_result: Result<(), DiskResumeError>,
        queued: Mutex<Vec<(String, String)>>,
        resumed: Mutex<Vec<(String, String, String)>>,
        disk_resumed: Mutex<Vec<(String, String)>>,
    }

    impl MockMessagingHost {
        fn new() -> Self {
            Self {
                cwd: PathBuf::from("/tmp"),
                needs_classifier: false,
                directory: false,
                resolutions: Vec::new(),
                session_entries: Vec::new(),
                queue_accepts: true,
                session_self_line: None,
                directory_groups: Vec::new(),
                probe_delivery: None,
                probe_subscription: None,
                no_directory_self_line: None,
                has_turn: false,
                resume_result: Ok(()),
                disk_resume_result: Ok(()),
                queued: Mutex::new(Vec::new()),
                resumed: Mutex::new(Vec::new()),
                disk_resumed: Mutex::new(Vec::new()),
            }
        }

        fn with_directory(self) -> Self {
            Self { directory: true, ..self }
        }

        fn with_resolution(self, to: &str, resolution: Resolution) -> Self {
            let mut resolutions = self.resolutions;
            resolutions.push((to.to_owned(), resolution));
            Self { resolutions, ..self }
        }

        fn with_entries(self, entries: Vec<AgentEntry>) -> Self {
            Self { session_entries: entries, ..self }
        }

        fn with_session_self_line(self, line: Option<String>) -> Self {
            Self { session_self_line: line, ..self }
        }

        fn with_no_directory_self_line(self, line: Option<String>) -> Self {
            Self { no_directory_self_line: line, ..self }
        }

        fn with_queue_accepts(self, accepts: bool) -> Self {
            Self { queue_accepts: accepts, ..self }
        }

        fn with_needs_classifier(self, needs: bool) -> Self {
            Self { needs_classifier: needs, ..self }
        }

        fn with_turn(self, has_turn: bool) -> Self {
            Self { has_turn, ..self }
        }

        fn with_probe_groups(self, groups: Vec<(&'static str, Vec<AgentEntry>)>) -> Self {
            Self { directory_groups: groups, ..self }
        }

        fn with_probe_subscription(self, outcome: DeliverOutcome) -> Self {
            Self { probe_subscription: Some(outcome), ..self }
        }

        fn with_resume(self, result: Result<(), String>) -> Self {
            Self { resume_result: result, ..self }
        }

        fn with_disk_resume(self, result: Result<(), DiskResumeError>) -> Self {
            Self { disk_resume_result: result, ..self }
        }

        fn queued(&self) -> Vec<(String, String)> {
            self.queued.lock().expect("the queued calls").clone()
        }

        fn resumed(&self) -> Vec<(String, String, String)> {
            self.resumed.lock().expect("the resumed calls").clone()
        }

        fn disk_resumed(&self) -> Vec<(String, String)> {
            self.disk_resumed.lock().expect("the disk resume calls").clone()
        }
    }

    impl MessagingHost for MockMessagingHost {
        fn cwd(&self) -> &Path {
            &self.cwd
        }

        fn send_message_needs_classifier(&self) -> bool {
            self.needs_classifier
        }

        fn has_session_agents(&self) -> bool {
            self.directory
        }

        fn resolution(&self, to: &str) -> Option<Resolution> {
            if !self.directory {
                return None;
            }
            Some(self.resolutions.iter().find(|(key, _)| key == to).map_or_else(
                || Resolution::NotFound {
                    suggestions: closest_suggestions(&self.session_entries, to),
                },
                |(_, resolution)| resolution.clone(),
            ))
        }

        fn queue_message(&self, id: &str, message: &str) -> bool {
            self.queued.lock().expect("the queued calls").push((id.to_owned(), message.to_owned()));
            self.queue_accepts
        }

        fn entries(&self) -> Vec<AgentEntry> {
            self.session_entries.clone()
        }

        fn self_line(&self) -> Option<String> {
            self.session_self_line.clone()
        }

        fn directory_groups(&self) -> Vec<(&'static str, Vec<AgentEntry>)> {
            self.directory_groups.clone()
        }

        fn deliver_probe(&self, to: &str, _message: &str) -> DeliverOutcome {
            self.probe_delivery.clone().unwrap_or_else(|| not_found(to, &[]))
        }

        fn subscribe_probe(&self, to: &str) -> DeliverOutcome {
            self.probe_subscription.clone().unwrap_or_else(|| not_found(to, &[]))
        }

        fn no_directory_self_line(&self, _cwd: &Path) -> Option<String> {
            self.no_directory_self_line.clone()
        }

        fn has_turn(&self) -> bool {
            self.has_turn
        }

        fn resume_subagent(
            &self,
            agent_id: &str,
            display: &str,
            message: &str,
        ) -> Result<(), String> {
            self.resumed.lock().expect("the resumed calls").push((
                agent_id.to_owned(),
                display.to_owned(),
                message.to_owned(),
            ));
            self.resume_result.clone()
        }

        fn resume_subagent_from_disk(
            &self,
            agent_id: &str,
            message: &str,
        ) -> Result<(), DiskResumeError> {
            self.disk_resumed
                .lock()
                .expect("the disk resume calls")
                .push((agent_id.to_owned(), message.to_owned()));
            self.disk_resume_result.clone()
        }
    }

    fn agent_entry(id: &str, name: Option<&str>, status: &str) -> AgentEntry {
        AgentEntry {
            id: id.to_owned(),
            name: name.map(str::to_owned),
            reference: subagent_ref(id),
            kind: "general-purpose".to_owned(),
            status: status.to_owned(),
            started_at_ms: u64::MAX,
        }
    }

    #[test]
    fn a_pure_idle_subscription_passes_the_empty_message_check() {
        assert_eq!(empty_message_refusal(&json!({"to": "worker", "notify_when_idle": true})), None);
        assert_eq!(
            empty_message_refusal(&json!({"to": "worker", "notify_when_idle": "true"})),
            None
        );
        assert_eq!(
            empty_message_refusal(
                &json!({"to": "worker", "message": "hi", "notify_when_idle": true})
            ),
            None
        );
        assert_eq!(
            empty_message_refusal(&json!({"to": "worker"})),
            Some("message must not be empty")
        );
        assert_eq!(
            empty_message_refusal(&json!({"to": "worker", "message": "  "})),
            Some("message must not be empty")
        );
        assert_eq!(
            empty_message_refusal(&json!({"to": "worker", "notify_when_idle": false})),
            Some("message must not be empty")
        );
        assert_eq!(
            empty_message_refusal(
                &json!({"to": "worker", "message": "", "notify_when_idle": "false"})
            ),
            Some("message must not be empty")
        );
    }

    #[test]
    fn a_plain_send_coerces_into_the_structured_message() {
        let coerced = coerce_send_input(&json!({"to": "worker", "message": "hi"}));
        assert_eq!(coerced["to"], "worker");
        assert_eq!(coerced["message"], "hi");
        assert_eq!(coerced["type"], "message");
        assert_eq!(coerced["recipient"], "worker");
        assert_eq!(coerced["content"], "hi");
        // The coerced object serialises in the reference's key order.
        assert_eq!(
            serde_json::to_string(&coerced).expect("the coerced input serialises"),
            r#"{"to":"worker","message":"hi","type":"message","recipient":"worker","content":"hi"}"#,
            "the reference emits these keys in this order"
        );
        // The coerced content the SendMessage echo carries is the first 50
        // columns of the message.
        let message = "x".repeat(80);
        let coerced = coerce_send_input(&json!({"to": "peer", "message": message}));
        assert_eq!(coerced["content"].as_str().map(str::chars).map(Iterator::count), Some(50));
        assert_eq!(coerced["message"].as_str(), Some(message.as_str()));
    }

    #[test]
    fn a_broadcast_send_is_refused_by_name() {
        let host = MockMessagingHost::new();
        let MessagingOutcome::Failed { message } =
            send_message(&host, &json!({"to": "*", "message": "hi"}))
        else {
            panic!("broadcast is refused");
        };
        assert_eq!(
            message,
            "<tool_use_error>broadcast (to: \"*\") is no longer supported \u{2014} send a message per recipient</tool_use_error>"
        );
    }

    #[test]
    fn a_missing_recipient_reports_the_inbox_off_sentence() {
        let host = MockMessagingHost::new();
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "nope", "message": "hi"}))
        else {
            panic!("the not-found answer is a data result");
        };
        assert_eq!(data["success"], false);
        assert_eq!(
            data["message"],
            "No agent named 'nope' is reachable.\nUse ListAgents to see everyone you can message."
        );
        assert_eq!(data["display"], "Not sent \u{2014} no agent named 'nope' is reachable.");
    }

    #[test]
    fn send_message_refuses_an_empty_recipient() {
        for to in ["", "   "] {
            let host = MockMessagingHost::new();
            let MessagingOutcome::Failed { message } =
                send_message(&host, &json!({"to": to, "message": "hi"}))
            else {
                panic!("an empty recipient is refused");
            };
            assert_eq!(message, "<tool_use_error>to must not be empty</tool_use_error>", "{to:?}");
        }
    }

    #[test]
    fn send_message_treats_main_with_a_ref_as_a_name_not_the_main_refusal() {
        let host = MockMessagingHost::new();
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "main [abcdef]", "message": "hi"}))
        else {
            panic!("the not-found answer is a data result");
        };
        assert_eq!(data["success"], false);
        assert_eq!(
            data["message"],
            "No agent named 'main [abcdef]' is reachable.\nUse ListAgents to see everyone you can message."
        );
    }

    #[test]
    fn send_message_refuses_the_main_name() {
        let host = MockMessagingHost::new();
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "main", "message": "hi"}))
        else {
            panic!("the main refusal is a data result");
        };
        assert_eq!(data["success"], false);
        assert_eq!(
            data["message"],
            "You are the main conversation \u{2014} \"main\" addresses you. Send to a named agent instead."
        );
        // A 3+ prefix of `main` is refused by the probe seam's own check.
        let MessagingOutcome::Sent { data: prefixed } =
            send_message(&host, &json!({"to": "mai", "message": "hi"}))
        else {
            panic!("the main refusal is a data result");
        };
        assert_eq!(prefixed["message"], data["message"]);
    }

    #[test]
    fn a_pure_subscription_asks_the_probe_seam() {
        let host = MockMessagingHost::new()
            .with_probe_subscription(DeliverOutcome::failure(IDLE_UNSUPPORTED));
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "worker", "notify_when_idle": true}))
        else {
            panic!("the subscription is a data result");
        };
        assert_eq!(data["success"], false);
        assert_eq!(data["message"], IDLE_UNSUPPORTED);
    }

    #[test]
    fn list_agents_with_no_directory_names_the_self_line_and_empty_listing() {
        let line = self_line("session-ab", "123456");
        let host = MockMessagingHost::new().with_no_directory_self_line(Some(line.clone()));
        let MessagingOutcome::Listed { listing } = list_agents(&host) else {
            panic!("the listing is a data result");
        };
        assert!(listing.starts_with("This session is "));
        assert!(listing.ends_with(EMPTY_LISTING));
        assert_eq!(listing, format!("{line}\n\n{EMPTY_LISTING}"));
    }

    #[test]
    fn list_agents_with_an_empty_directory_and_a_self_line_prints_both() {
        let line = self_line("project-ab", "123456");
        let host =
            MockMessagingHost::new().with_directory().with_session_self_line(Some(line.clone()));
        let MessagingOutcome::Listed { listing } = list_agents(&host) else {
            panic!("the listing is a data result");
        };
        assert_eq!(listing, format!("{line}\n\n{EMPTY_LISTING}"));
    }

    #[test]
    fn list_agents_with_an_unaddressable_name_omits_the_self_line() {
        let host = MockMessagingHost::new()
            .with_directory()
            .with_session_self_line(None)
            .with_no_directory_self_line(Some(self_line("session-ab", "123456")));
        let MessagingOutcome::Listed { listing } = list_agents(&host) else {
            panic!("the listing is a data result");
        };
        assert!(!listing.contains("This session is"), "{listing}");
        assert_eq!(listing, "No reachable agents.");
    }

    #[test]
    fn list_agents_prints_a_running_background_subagent_and_keeps_completed_foreground_out() {
        let host = MockMessagingHost::new()
            .with_directory()
            .with_entries(vec![agent_entry("a0123456789abcdef", None, "running")])
            .with_session_self_line(Some(self_line("project-ab", "123456")));
        let MessagingOutcome::Listed { listing } = list_agents(&host) else {
            panic!("the listing is a data result");
        };
        assert!(
            listing.starts_with(
                "This session is project-ab [123456] \u{2014} the name other sessions use to message it (it is not listed below; a message to it would be a message to yourself).\n\nSubagents (1):\n  a0123456789abcdef  \u{b7}  general-purpose  \u{b7}  running  \u{b7}  started 0s ago"
            ),
            "{listing}"
        );
    }

    #[test]
    fn list_agents_adds_the_probe_directory_groups() {
        let host = MockMessagingHost::new()
            .with_directory()
            .with_entries(vec![agent_entry("a0123456789abcdef", None, "running")])
            .with_session_self_line(Some(self_line("project-ab", "123456")))
            .with_probe_groups(vec![
                ("Peers", vec![agent_entry("worker-1", Some("worker"), "idle")]),
                ("Empty", Vec::new()),
            ]);
        let MessagingOutcome::Listed { listing } = list_agents(&host) else {
            panic!("the listing is a data result");
        };
        let session_at = listing.find("Subagents (1):").expect("the session group prints");
        let peers_at = listing.find("Peers (1):").expect("the probe group prints");
        assert!(session_at < peers_at, "{listing}");
        assert!(listing.contains("  worker ["), "{listing}");
        assert!(
            listing.contains("  \u{b7}  general-purpose  \u{b7}  idle  \u{b7}  started "),
            "{listing}"
        );
        assert!(!listing.contains("Empty ("), "{listing}");
    }

    #[test]
    fn send_message_queues_a_message_to_a_running_agent() {
        let id = "a0123456789abcdef";
        let host = MockMessagingHost::new()
            .with_directory()
            .with_resolution(
                "alpha",
                Resolution::Live { id: id.to_owned(), display: "alpha".to_owned() },
            )
            .with_queue_accepts(true);
        let MessagingOutcome::Sent { data } = send_message(
            &host,
            &json!({"to": "alpha", "message": "live hello", "summary": "live test"}),
        ) else {
            panic!("a live send is a data result");
        };
        assert_eq!(data["success"], true);
        assert_eq!(data["message"], "Message queued for delivery to alpha at its next tool round.");
        assert_eq!(data["pin"]["id"], id);
        assert_eq!(data["pin"]["name"], "alpha");
        assert_eq!(data["pin"]["ref"], subagent_ref(id));
        assert_eq!(
            serde_json::to_string(&data).expect("the data serialises"),
            format!(
                "{{\"success\":true,\"message\":\"Message queued for delivery to alpha at its next tool round.\",\"pin\":{{\"id\":\"{id}\",\"name\":\"alpha\",\"ref\":\"{}\"}}}}",
                subagent_ref(id)
            )
        );
        let text =
            serde_json::to_string(&send_block_data(&data)).expect("the block data serialises");
        assert!(!text.contains("display"));
        // The message landed on the running agent's queue.
        assert_eq!(host.queued(), vec![(id.to_owned(), "live hello".to_owned())]);
    }

    #[test]
    fn send_message_refuses_notify_when_idle_for_a_subagent() {
        let id = "a0123456789abcdef";
        let host = MockMessagingHost::new()
            .with_directory()
            .with_resolution(id, Resolution::Live { id: id.to_owned(), display: id.to_owned() });
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": id, "notify_when_idle": true}))
        else {
            panic!("the refusal is a data result");
        };
        assert_eq!(data["success"], false);
        assert_eq!(data["message"], IDLE_UNSUPPORTED);
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": id, "message": "x", "notify_when_idle": true}))
        else {
            panic!("the refusal is a data result");
        };
        assert_eq!(data["message"], format!("{IDLE_UNSUPPORTED}{IDLE_NOT_DELIVERED}"));
    }

    #[test]
    fn send_message_refuses_notify_when_idle_for_a_stopped_subagent() {
        let id = "a0123456789abcdef";
        let host = MockMessagingHost::new()
            .with_directory()
            .with_resolution(
                "alpha",
                Resolution::Stopped { id: id.to_owned(), display: "alpha".to_owned() },
            )
            .with_turn(true);
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "alpha", "notify_when_idle": true}))
        else {
            panic!("the refusal is a data result");
        };
        assert_eq!(data["success"], false);
        assert_eq!(data["message"], IDLE_UNSUPPORTED);
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "alpha", "message": "x", "notify_when_idle": true}))
        else {
            panic!("the refusal is a data result");
        };
        assert_eq!(data["message"], format!("{IDLE_UNSUPPORTED}{IDLE_NOT_DELIVERED}"));
        assert!(host.resumed().is_empty(), "no resume attempt is made");
    }

    #[test]
    fn send_message_asks_the_classifier_when_the_host_requires_it() {
        // In the port the classifier gate combines the mode, the auto-allow
        // flag, the hook allow and a SendMessage allow rule; the connector
        // computes that condition in `send_message_needs_classifier`, so this
        // test pins the module's half: the gate asks when the host says so and
        // proceeds when it does not.
        let asking = MockMessagingHost::new().with_needs_classifier(true);
        let input = json!({"to": "peer", "message": "hi"});
        assert!(matches!(send_message(&asking, &input), MessagingOutcome::NeedsClassifier));
        let allowed = MockMessagingHost::new();
        assert!(matches!(send_message(&allowed, &input), MessagingOutcome::Sent { .. }));
    }

    #[test]
    fn send_message_suggests_a_named_agent_for_a_close_miss() {
        let id = "a0123456789abcdef";
        let host = MockMessagingHost::new().with_directory().with_entries(vec![agent_entry(
            id,
            Some("alpha"),
            "running",
        )]);
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "alpah", "message": "hi"}))
        else {
            panic!("the not-found answer is a data result");
        };
        assert_eq!(data["success"], false);
        let reference = subagent_ref(id);
        assert_eq!(
            data["message"],
            format!(
                "No agent named 'alpah' is reachable. Did you mean: alpha [{reference}]?\nUse ListAgents to see everyone you can message."
            )
        );
        assert_eq!(
            data["display"],
            "Not sent \u{2014} no agent named 'alpah' is reachable. Did you mean: alpha?"
        );
    }

    #[test]
    fn send_message_resumes_a_stopped_agent_through_the_turn_bridge() {
        let id = "a0123456789abcdef";
        let host = MockMessagingHost::new()
            .with_directory()
            .with_resolution(
                "alpha",
                Resolution::Stopped { id: id.to_owned(), display: "alpha".to_owned() },
            )
            .with_turn(true);
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "alpha", "message": "back to work"}))
        else {
            panic!("a resume is a data result");
        };
        assert_eq!(data["success"], true);
        assert_eq!(data["message"], "Resuming agent alpha");
        assert_eq!(data["resumedAgentId"], id);
        assert_eq!(data["pin"]["id"], id);
        assert_eq!(data["pin"]["name"], "alpha");
        assert_eq!(data["pin"]["ref"], subagent_ref(id));
        assert_eq!(
            host.resumed(),
            vec![(id.to_owned(), "alpha".to_owned(), "back to work".to_owned())]
        );
    }

    #[test]
    fn send_message_reports_a_failed_resume_and_a_missing_turn() {
        let id = "a0123456789abcdef";
        let failed = MockMessagingHost::new()
            .with_directory()
            .with_resolution(
                "alpha",
                Resolution::Stopped { id: id.to_owned(), display: "alpha".to_owned() },
            )
            .with_turn(true)
            .with_resume(Err("bridge closed".to_owned()));
        let MessagingOutcome::Sent { data } =
            send_message(&failed, &json!({"to": "alpha", "message": "hi"}))
        else {
            panic!("a failed resume is a data result");
        };
        assert_eq!(data["success"], false);
        assert_eq!(data["message"], "Agent \"alpha\" could not be resumed: bridge closed");

        let no_turn = MockMessagingHost::new().with_directory().with_resolution(
            "alpha",
            Resolution::Stopped { id: id.to_owned(), display: "alpha".to_owned() },
        );
        let MessagingOutcome::Sent { data } =
            send_message(&no_turn, &json!({"to": "alpha", "message": "hi"}))
        else {
            panic!("a missing turn is a data result");
        };
        assert_eq!(
            data["message"],
            format!("Agent \"alpha\" could not be resumed: No transcript found for agent ID: {id}")
        );
        assert!(no_turn.resumed().is_empty());
    }

    #[test]
    fn send_message_resumes_a_live_agent_that_settled_before_the_queue() {
        let id = "a0123456789abcdef";
        let host = MockMessagingHost::new()
            .with_directory()
            .with_resolution(
                "alpha",
                Resolution::Live { id: id.to_owned(), display: "alpha".to_owned() },
            )
            .with_queue_accepts(false)
            .with_turn(true);
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": "alpha", "message": "hi"}))
        else {
            panic!("a resume is a data result");
        };
        assert_eq!(data["success"], true);
        assert_eq!(data["message"], "Resuming agent alpha");
        assert_eq!(data["resumedAgentId"], id);
    }

    #[test]
    fn send_message_resumes_a_persisted_agent_from_disk_by_agent_id() {
        let id = "a0123456789abcdef";
        let host = MockMessagingHost::new()
            .with_directory()
            .with_entries(vec![agent_entry(id, None, "completed")])
            .with_turn(true);
        let MessagingOutcome::Sent { data } =
            send_message(&host, &json!({"to": id, "message": "hi"}))
        else {
            panic!("a disk resume is a data result");
        };
        assert_eq!(data["success"], true);
        assert_eq!(data["message"], "Resuming agent a012345");
        assert_eq!(data["resumedAgentId"], id);
        assert_eq!(data["pin"]["id"], id);
        assert_eq!(data["pin"]["name"], id);
        assert_eq!(data["pin"]["ref"], subagent_ref(id));
        assert_eq!(host.disk_resumed(), vec![(id.to_owned(), "hi".to_owned())]);
        // The recipient goes through JavaScript trim before the agent-id
        // check: U+FEFF and spaces are dropped, so the bare id is resumed.
        let trimmed = MockMessagingHost::new()
            .with_directory()
            .with_entries(vec![agent_entry(id, None, "completed")])
            .with_turn(true);
        let MessagingOutcome::Sent { data } =
            send_message(&trimmed, &json!({"to": format!("\u{feff} {id} "), "message": "hi"}))
        else {
            panic!("a disk resume is a data result");
        };
        assert_eq!(data["success"], true);
        assert_eq!(data["resumedAgentId"], id);
        assert_eq!(trimmed.disk_resumed(), vec![(id.to_owned(), "hi".to_owned())]);
        // NEL (U+0085) is not JavaScript whitespace, so the raw NEL-prefixed
        // recipient is passed as the agent id, fails the agent-id shape and
        // falls through to the not-found answer with no disk lookup.
        let nel = MockMessagingHost::new()
            .with_directory()
            .with_entries(vec![agent_entry(id, None, "completed")])
            .with_turn(true);
        let nel_to = format!("\u{0085}{id}");
        let MessagingOutcome::Sent { data } =
            send_message(&nel, &json!({"to": nel_to, "message": "hi"}))
        else {
            panic!("a not-found answer is a data result");
        };
        assert_eq!(data["success"], false);
        assert_eq!(
            data["message"],
            format!(
                "No agent named '{nel_to}' is reachable.\nUse ListAgents to see everyone you can message."
            )
        );
        assert!(nel.disk_resumed().is_empty());
    }

    #[test]
    fn send_message_reports_a_persisted_resume_from_disk_failure() {
        let id = "a0123456789abcdef";
        let missing = MockMessagingHost::new()
            .with_directory()
            .with_turn(true)
            .with_disk_resume(Err(DiskResumeError::NoTranscript));
        let MessagingOutcome::Sent { data } =
            send_message(&missing, &json!({"to": id, "message": "hi"}))
        else {
            panic!("a failed disk resume is a data result");
        };
        assert_eq!(data["success"], false);
        assert_eq!(
            data["message"],
            format!(
                "Agent \"{id}\" could not be resumed: No transcript found for agent ID: {id}. If you read this id in a message from another Forge process (e.g. the lead's subagent, seen from a teammate pane), it never ran in this session \u{2014} reply through \"team-lead\" or the session that sent it instead of the raw id."
            )
        );
        // No turn: the same sentence, without a disk lookup.
        let no_turn = MockMessagingHost::new().with_directory();
        let MessagingOutcome::Sent { data } =
            send_message(&no_turn, &json!({"to": id, "message": "hi"}))
        else {
            panic!("a missing turn is a data result");
        };
        assert_eq!(
            data["message"],
            format!(
                "Agent \"{id}\" could not be resumed: No transcript found for agent ID: {id}. If you read this id in a message from another Forge process (e.g. the lead's subagent, seen from a teammate pane), it never ran in this session \u{2014} reply through \"team-lead\" or the session that sent it instead of the raw id."
            )
        );
        assert!(no_turn.disk_resumed().is_empty());
        // A non-id miss falls to the ordinary not-found answer without a
        // transcript lookup.
        let miss = MockMessagingHost::new().with_directory().with_turn(true);
        let MessagingOutcome::Sent { data } =
            send_message(&miss, &json!({"to": "nope", "message": "hi"}))
        else {
            panic!("a miss is a data result");
        };
        assert_eq!(
            data["message"],
            "No agent named 'nope' is reachable.\nUse ListAgents to see everyone you can message."
        );
        assert!(miss.disk_resumed().is_empty());
        // Other: the rendered error appended to the resume sentence.
        let errored = MockMessagingHost::new()
            .with_directory()
            .with_turn(true)
            .with_disk_resume(Err(DiskResumeError::Other("disk read failed".to_owned())));
        let MessagingOutcome::Sent { data } =
            send_message(&errored, &json!({"to": id, "message": "hi"}))
        else {
            panic!("a failed disk resume is a data result");
        };
        assert_eq!(
            data["message"],
            format!("Agent \"{id}\" could not be resumed: disk read failed")
        );
    }

    #[test]
    fn send_block_data_drops_display_and_keeps_the_key_order() {
        let data = json!({
            "success": false,
            "message": "Not sent",
            "display": "Not sent \u{2014} nope",
            "resumedAgentId": "a0123456789abcdef",
            "msg_id": "m1",
            "pin": {"id": "a0123456789abcdef", "name": "alpha", "ref": "a1b2c3"},
        });
        let block = send_block_data(&data);
        assert!(block.get("display").is_none());
        assert_eq!(
            serde_json::to_string(&block).expect("the block data serialises"),
            r#"{"success":false,"message":"Not sent","resumedAgentId":"a0123456789abcdef","msg_id":"m1","pin":{"id":"a0123456789abcdef","name":"alpha","ref":"a1b2c3"}}"#
        );
        assert_eq!(data["display"], "Not sent \u{2014} nope");
    }
}
