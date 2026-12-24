//! Stream-json line encode / decode.
//!
//! The decoder and the wire shapes live in forge-primitives' CLI subtree;
//! this module re-exports the decoder and keeps the SDK's [`Error`] on the
//! encode entry points so their signatures stay unchanged.

use serde_json::Value;

use crate::Error;

pub use forge_primitives::cli::codec::{CodecError, DecodedLine, decode_dispatch};

/// Encode a user prompt as one line of stream-json input.
///
/// Returns a string terminated by `\n` suitable for writing directly to the
/// subprocess's stdin.
///
/// `uuid` is the prompt's own id, and it is stamped on every frame: the CLI
/// emits that prompt's `command_lifecycle` frames (queued, started, …) only
/// when the frame carries one (measured: zero frames without), and a reused id
/// makes the CLI drop the prompt outright with no error anywhere. Mint a fresh
/// one per send ([`crate::request_id::next_prompt_id`]).
///
/// # Errors
///
/// [`Error::MessageParse`] wrapping a JSON serialization failure
/// (extraordinarily rare for string inputs; included for totality).
pub fn encode_user_prompt(prompt: &str, session_id: &str, uuid: &str) -> Result<String, Error> {
    forge_primitives::cli::codec::encode_user_prompt(prompt, session_id, uuid).map_err(Error::from)
}

/// Encode a user-turn line with structured content blocks (text +
/// image) as the message body. Use this when the prompt includes
/// images or other non-text blocks; for plain text use
/// [`encode_user_prompt`] which emits the simpler bare-string form.
///
/// `content` is forwarded verbatim as the message body's `content`
/// field - callers must build CLI-compatible block objects (e.g.
/// `{"type":"text","text":"..."}`,
/// `{"type":"image","source":{...}}`).
///
/// `uuid` is stamped as it is on the text form, for the same reason.
///
/// # Errors
///
/// [`Error::MessageParse`] wrapping a JSON serialization failure.
pub fn encode_user_prompt_with_content(
    content: &[Value],
    session_id: &str,
    uuid: &str,
) -> Result<String, Error> {
    forge_primitives::cli::codec::encode_user_prompt_with_content(content, session_id, uuid)
        .map_err(Error::from)
}
