//! Request ID generator for outbound `control_request` frames.
//!
//! Shape: `forge_<counter>_<hex8>` (e.g. `forge_42_3a9f2b0e`). The
//! `forge_` prefix lets stream-json logs distinguish
//! forge-sdk-originated requests from CLI-originated ones at a
//! glance. The CLI treats request IDs as opaque - it only echoes
//! them back in the matching `control_response` - so the prefix
//! has no wire-protocol effect.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a new opaque request id in the shape `forge_<counter>_<hex8>`.
/// The 8-hex (4 bytes) suffix is random. Falls back to counter bytes
/// if `getrandom` fails - surfaces a one-shot `tracing::warn!` so a
/// sandboxed runtime where the entropy source is unreachable
/// (chroot without `/dev/urandom`, seccomp filter, etc.) is visible
/// to log readers without breaking ID generation.
pub fn next() -> String {
    mint("forge")
}

/// Generate a new prompt id in the shape `forge_prompt_<counter>_<hex8>`.
///
/// Stamped as the `uuid` on every user frame forge writes. The CLI echoes it
/// back on each of that prompt's `command_lifecycle` frames, which is what
/// lets a view key a queued card to its own send; the distinct prefix keeps
/// prompt ids apart from control request ids in a stream-json log.
///
/// Never reuse one: the CLI treats a repeated id as a duplicate and drops the
/// prompt silently (measured, no frames and no delivery).
pub fn next_prompt_id() -> String {
    mint("forge_prompt")
}

/// Generate a new prompt id for a prompt forge's own machinery dispatches: a
/// chase nudge, a browser warning, a kick, an auto-continue.
///
/// **The distinct prefix is a marker, not decoration.** The id is the only
/// fact about the sender the CLI carries into the transcript - as a row's
/// `uuid`, or the `source_uuid` of its queued attachment - so a view keys on
/// the prefix to draw the machinery's words as a work row rather than as the
/// reader's own, and a reloaded row draws what the live one did. The CLI
/// treats ids as opaque, so the prefix has no wire-protocol effect.
pub fn next_forged_prompt_id() -> String {
    mint("forge_nudge")
}

/// Generate a prompt id for a handoff's procedure prompts: the judgment prompt
/// forge itself writes, which asks the handing-over session to run the handoff
/// skill, and the successor brief forge writes as the new session's first
/// turn.
///
/// **The extra segment sits under the machinery's prefix on purpose.** Every
/// row that reads `forge_nudge_` to tell the machinery's words from the
/// reader's keeps answering the same way, while a view that knows the longer
/// prefix draws the procedure as its own row. A client that does not know it
/// falls back to the ordinary machinery row rather than to the reader's own.
pub fn next_handoff_prompt_id() -> String {
    mint(HANDOFF_PROMPT_PREFIX)
}

/// The prefix [`next_handoff_prompt_id`] mints under, shared so a reader
/// matching the procedure row and the mint cannot drift apart.
pub const HANDOFF_PROMPT_PREFIX: &str = "forge_nudge_handoff";

/// The mint itself: `<prefix>_<counter>_<hex8>`, with the counter-derived
/// suffix standing in when the entropy source is unreachable.
fn mint(prefix: &str) -> String {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0_u8; 4];
    if let Err(e) = getrandom::fill(&mut bytes) {
        static LOGGED_ONCE: AtomicBool = AtomicBool::new(false);
        if !LOGGED_ONCE.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                error = %e,
                "getrandom failed; falling back to counter-derived id suffix"
            );
        }
        bytes.copy_from_slice(&n.to_le_bytes()[..4]);
    }
    format!("{prefix}_{n}_{}", hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two namespaces are a view's marker: it tells the machinery's
    /// prompts from the reader's own by the prefix alone, so a renamed
    /// mint silently redraws one as the other.
    #[test]
    fn the_minted_prefixes_separate_the_machinery_from_the_reader() {
        assert!(next_prompt_id().starts_with("forge_prompt_"), "a reader's send");
        assert!(next_forged_prompt_id().starts_with("forge_nudge_"), "the machinery's own");
    }

    /// **The procedure's id is still the machinery's.** Its marker is the extra
    /// segment, so every existing check keeps matching it while a view can pick
    /// it out; a mint outside `forge_nudge_` would redraw it as the reader's.
    #[test]
    fn the_procedure_prompt_is_a_machinery_row_with_its_own_marker() {
        let id = next_handoff_prompt_id();
        assert!(id.starts_with("forge_nudge_handoff_"), "the procedure's own marker: {id}");
        assert!(id.starts_with("forge_nudge_"), "and still the machinery's: {id}");
    }
}
