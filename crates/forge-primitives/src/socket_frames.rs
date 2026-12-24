//! The socket's binary frame tags, shared by every Rust half that speaks it.

/// The binary kind a compressed JSON frame crosses as.
///
/// Kinds 0, 1 and 2 are a dictation frame, a browser frame and its audio, all
/// `forge-server`'s own. This one is a whole `ServerMessage` body, gzipped,
/// for a client that declared `deflate=1` on its socket URL: the server's
/// connection builds it and the shell's socket decodes it, so the tag lives
/// here rather than as a copy in each.
pub const COMPRESSED_JSON_TAG: u8 = 3;

/// The answer a subscribe owes when the subject it named was released before
/// any read for it could land.
///
/// **Shared by both Rust halves and the page**: the server's connection
/// answers a released ask with this sentence, and the shell's socket and the
/// page's ordering layers read it back to tell that bookkeeping from the
/// seat's own refusal. `client/src/protocol.ts` keeps its own literal copy of
/// this sentence, pinned by a test here so the two cannot drift.
pub const RELEASED_BEFORE_ANSWER: &str = "the seat was released before its read answered";

#[cfg(test)]
mod tests {
    use super::{COMPRESSED_JSON_TAG, RELEASED_BEFORE_ANSWER};

    /// `client/src/socket.ts` keeps its own copy of this tag, because a page
    /// is not a Rust half. Renumbering the tag here without that copy is a
    /// frame no browser can read.
    #[test]
    fn the_compressed_tag_is_the_one_the_web_page_hardcodes() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../client/src/socket.ts");
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is readable: {error}", path.display()));
        let assignment = format!("const COMPRESSED_JSON_TAG = {COMPRESSED_JSON_TAG};");
        assert!(
            source.contains(&assignment),
            "client/src/socket.ts no longer carries `{assignment}`, so the two copies drifted",
        );
    }

    /// **The page's copy of the released-before-answer sentence is pinned to
    /// this constant.** The page compares the sentence too now, so a reword
    /// here without the literal in `client/src/protocol.ts` would leave the
    /// page reading a released error as a refusal.
    #[test]
    fn the_web_page_keeps_the_released_sentence_literal() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../client/src/protocol.ts");
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is readable: {error}", path.display()));
        let assignment =
            format!("export const RELEASED_BEFORE_ANSWER = '{RELEASED_BEFORE_ANSWER}';");
        assert!(
            source.contains(&assignment),
            "client/src/protocol.ts no longer carries `{assignment}`, so the two copies drifted",
        );
    }
}
