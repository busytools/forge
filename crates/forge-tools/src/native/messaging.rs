//! The pure messaging helpers the `SendMessage` and `ListAgents` tools and
//! the connector's validation and hooks share.
//!
//! Moved from the claude-headless port's `messaging.rs`: the agent entry,
//! suggestion and delivery-outcome types, the idle-notice and listing
//! constants, and the name, address, ref, listing-row and not-found helpers.
//! The session directory registry, the probe delivery and the engine resume
//! hooks stay host-side.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::native::js::{is_js_space, js_trim};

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

/// The 6-hex session ref `sha256("session:" + socket)[:6]`.
pub fn session_ref(socket: &str) -> String {
    sha256_hex(&format!("session:{socket}"))[..6].to_owned()
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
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
    static CONTROL_OR_FORMAT: OnceLock<Option<regex::Regex>> = OnceLock::new();
    match CONTROL_OR_FORMAT.get_or_init(|| regex::Regex::new(r"[\p{Cc}\p{Cf}]").ok()) {
        Some(pattern) => pattern.is_match(character.encode_utf8(&mut [0_u8; 4])),
        None => character.is_control(),
    }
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
    name.starts_with('/') && name.ends_with(".sock") && !name.chars().any(is_js_space)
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
                .map(|(name, _)| name.to_owned())
                .unwrap_or_else(|| display.clone());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_normalise_the_way_the_registry_does() {
        assert_eq!(normalize_name("  My  Worker "), "my-worker");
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
}
