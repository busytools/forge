//! Forge's transcript reader shapes: a scan's rows and compaction count, the
//! synthesized conversation, and the byte-anchored page a walk stops at.

use crate::cli::messages::Message;
use crate::cli::public_types::SessionMessage;

/// A session transcript's replayable rows plus the compaction count
/// recovered from the same pass over the file.
///
/// The count rides this pass rather than a second read of the file: a
/// transcript that has compacted is usually a large one, so re-reading it
/// for the number would land on the resume path for exactly the sessions
/// it is about. It is also taken before the dispatch filter, so it can
/// exceed what the rows in `messages` add up to.
#[derive(Debug, Default)]
pub struct SessionHistory {
    /// The rows that replay, in file order.
    pub messages: Vec<SessionMessage>,
    /// `compact_boundary` rows seen in the transcript.
    pub compaction_count: u32,
}

/// A session transcript's rows synthesized into wire shape, plus the
/// compaction count recovered from the same pass over the file.
///
/// The count rides the same pass rather than a second read, for the
/// reason [`SessionHistory`] gives.
#[derive(Debug, Default)]
pub struct ConversationHistory {
    /// The frames that replay, in file order, each stamped with the
    /// session it was read for.
    pub messages: Vec<Message>,
    /// `compact_boundary` rows seen in the transcript.
    pub compaction_count: u32,
    /// The session this read's rows belong to - the file's own, or the one a
    /// resume re-stamps them with - so a copy seeded from the read says which
    /// run it holds (#2256).
    pub session_id: Option<String>,
}

/// A span of a session's transcript, read for a page below the window a
/// conversation is kept in.
///
/// **The rows stand on their own coordinates.** A page below the window's
/// floor is a running turn's older rows, and the conversation's frame
/// numbering cannot say where they are: a window whose front is a cut inside a
/// running turn holds frames the CLI streamed and never wrote, so a numbering
/// counting them cannot be lined up against the file's rows with arithmetic.
/// Each row's own byte is the coordinate that needs no numbering, and a page
/// cut on those carries the byte its oldest row starts at.
#[derive(Debug, Default)]
pub struct TranscriptSpan {
    /// The rows, in conversation order, each older than the boundary the read
    /// was asked to end at.
    pub messages: Vec<Message>,
    /// The byte each row of [`Self::messages`] starts at, aligned with it.
    pub offsets: Vec<u64>,
    /// Whether the read reached the transcript's own first row, so nothing
    /// sits above this span.
    pub exhausted: bool,
}

/// Where a transcript read stopped, for the read below it.
///
/// A walk down a transcript hands this back as the next read's boundary: with
/// the byte [`Self::offset`] known the read seeks rather than searches, and
/// the row id beside it is what says the file is still the one that was read -
/// a resumed or rewritten transcript carries a different row at that byte,
/// which sends the read back to searching for the row by id, and to the empty
/// page when nothing lines up either way.
#[derive(Debug, Default, Clone)]
pub struct TranscriptAnchor {
    /// The id of the row a read's window ends at, when the row carries one.
    pub row: String,
    /// The byte that row starts at, when a read has seen it.
    pub offset: Option<u64>,
}
