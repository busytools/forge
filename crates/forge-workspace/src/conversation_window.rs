//! The window a conversation is cut to when it is held or handed over.
//!
//! **One window, applied at every boundary.** The transport's copy of a
//! seat's conversation lives in one, and a `Connected` cuts a resume's whole
//! transcript to one before it rides an update - so a read that was 2.5 GiB on
//! the seat #2150 was filed from is not copied per subscriber. The fan-out's
//! ring is sized from the same caps, because a ring exists to fill a copy that
//! is behind.
//!
//! **A window is bounded by frames and by bytes.** The byte ceiling charges
//! each held frame as the memory it keeps - its wire bytes plus a fixed
//! per-message overhead - rather than as the JSON it would serialise to. The
//! count alone let a giant seat's window weigh 319 MiB (measured 2026-10-17
//! on the seat #1637 was filed from, in the frames a read serves -
//! [`CONVERSATION_CAP_BYTES`] names the basis, and why the file's own lines
//! read as about half of it) - and it is not the window's own weight that
//! bites: a page is cut from the window, so a ceiling ABOVE the newest twenty
//! turns changes nothing a reader feels. [`CONVERSATION_CAP_BYTES`] carries
//! where the byte ceiling's number comes from and what it deliberately changes
//! on the seats that reach it: a page there is the window whole rather than
//! the newest twenty turns, and the history above it is reached the way any
//! window's is, a `more` below the floor answered from the transcript.
//!
//! **And both cuts land on a turn's first frame.** A window starting part-way
//! through a turn serves its first turn with the head missing, so what the cap
//! sheds is counted to a frame a turn opens at - one cut, shared by both entry
//! points, and [`crate::conversation_turns`] is where a turn opens. The one
//! case with no whole turn to land on is a turn heavier than both ceilings
//! and their slack: there the cut is made inside it, and the frames it keeps
//! are the newest ones.

use forge_primitives::Message;

/// How many messages one copy of a conversation keeps.
///
/// **Sized from the read that consumes it.** Every page a client is handed is
/// the newest twenty turns, and across the eight largest transcripts measured
/// on a live machine that window spans 85 to 1,270 messages, with the heaviest
/// twenty-turn run at 2,799 - so the cap holds every window any of them would
/// serve. What it buys is a copy that stops tracking its transcript's length:
/// the live heap grew a pair of ~90MB contiguous buffers an hour through the
/// copies that used to exist, and a copy held in a cap-sized window cannot
/// reach one.
///
/// **The count is one of two ceilings.** [`CONVERSATION_CAP_BYTES`] bounds the
/// same window by weight, because on the seats that made #1637 four thousand
/// frames is not a bound a reader can feel.
pub const CONVERSATION_CAP: usize = 4_000;

/// A cap under the window it serves cannot reach back over it: 2,799 messages
/// is the heaviest twenty-turn run measured across the eight largest
/// transcripts on the author's machine (2026-10-05), and every subscribe
/// carries twenty turns. Checked at compile time, so a re-tune under it is a
/// build that never runs rather than a page that quietly loses turns.
const _: () = assert!(
    CONVERSATION_CAP >= 2_799,
    "the cap cannot reach back over the heaviest twenty-turn run measured",
);

/// How far past the cap a copy may grow before the drop runs.
///
/// The drop rebuilds what it keeps into an allocation of its own, so running
/// it on every append past the cap would pay that rebuild per frame instead of
/// once per slack - and the slack costs a proportion of the cap, not a second
/// conversation.
pub const CONVERSATION_SLACK: usize = 1_000;

/// How many bytes one copy of a conversation keeps, as held frames are
/// charged: the wire bytes a page would carry plus [`MESSAGE_OVERHEAD_BYTES`]
/// per message.
///
/// **Sized from the seats that made #1637, and it binds only them.** Across
/// the seven largest transcripts on the author's machine (2026-10-17) every
/// window outside the two giant seats weighs 8.7-23.4 MiB and serves a
/// twenty-turn page of 0.8-5.2 MiB, while the giants' windows weigh 319 and
/// 467 MiB and their pages 95 and 105 MiB - about 2x under the client's
/// 256 MiB frame cap rather than orders under it. 64 MiB leaves every ordinary
/// seat untouched and comes down on exactly the giants, where the count alone
/// could not: what those seats serve on open becomes the window whole rather
/// than the newest twenty turns, and the rest of the history is reached the
/// way any window's is - a `more` below the floor, answered from the
/// transcript.
///
/// **Every figure above weighs the frames a read serves, the shape a page
/// carries, and the ceiling charges that plus the fixed per-message overhead
/// [`MESSAGE_OVERHEAD_BYTES`] documents.** A served frame runs within a percent
/// of the transcript row it came from (measured over the newest four thousand),
/// while roughly half of a giant transcript's LINES are rows no reader is
/// served: control bookkeeping (`worktree-state`, `tag`, `last-prompt`, `mode`,
/// `queue-operation` and the like - about 32,000 of 114,000 on the seat
/// measured) and attachment rows that are not queued commands
/// (`hook_success`, `total_tokens_reminder` and the like). A measurement taken
/// from the file's newest lines therefore finds
/// about half the frames and about half the bytes, which is the disagreement a
/// re-measurement from disk runs into.
pub const CONVERSATION_CAP_BYTES: usize = 64 << 20;

/// How far past the byte cap a copy may grow before the drop runs. A quarter
/// of the cap, as the count's slack is, and it is also the room a turn
/// crossing the byte line is kept whole in.
pub const CONVERSATION_SLACK_BYTES: usize = 16 << 20;

/// What a held message costs beyond its wire bytes, as the window's byte
/// ceiling and the transport's total budget charge it.
///
/// **Measured, because the wire is not what a copy costs.** A held message
/// keeps the `Message` struct and its envelopes, its `Extras` and
/// `tool_use_result` value trees, its entry in the window's size list, and
/// the fold's rendered spans - none of which the serde_json length counts.
/// Fitted on a scratch server against two resumed seats (2026-12-01): heap
/// grew by 1.0 x the held wire bytes plus 1.05 KB per held message (17.0 MB of
/// wire -> 21.06 MB of heap; 33.4 -> 37.3), and a seat of ~170 B messages
/// cost 6.5-11x its wire. This constant is that fit taken with headroom, so
/// a window of small messages is charged near what it retains rather than
/// what it would serialise as.
pub const MESSAGE_OVERHEAD_BYTES: usize = 1_536;

/// The two ceilings one cut answers to, as a value.
///
/// The shipped numbers are [`WINDOW`]; the cut is a parameter over them so a
/// test can drive it at a ceiling a fixture can reach.
#[derive(Clone, Copy)]
struct Budget {
    /// Frames the window keeps, and how far past that a drop may run at.
    count: usize,
    count_slack: usize,
    /// Charged bytes the window keeps (wire plus [`MESSAGE_OVERHEAD_BYTES`]
    /// per message), and how far past that a drop may run at.
    bytes: usize,
    byte_slack: usize,
}

/// The ceilings the shipped window answers to.
const WINDOW: Budget = Budget {
    count: CONVERSATION_CAP,
    count_slack: CONVERSATION_SLACK,
    bytes: CONVERSATION_CAP_BYTES,
    byte_slack: CONVERSATION_SLACK_BYTES,
};

/// What a window's cut shed: the frames it dropped, and the thinking growth
/// the drop took out of the newest turn.
///
/// **The second number is a reader's debt.** A cut inside a running turn takes
/// its counter frames, and a page of what survives sums to less than the turn
/// spent - so the share the cut took is carried to the page that serves the
/// turn, which folds it back into the first counter it carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shed {
    /// The frames the cut dropped.
    pub frames: usize,
    /// The `estimated_tokens_delta` of the dropped counters belonging to the
    /// turn open at the window's end.
    pub thinking: i64,
}

/// One conversation's newest window, and what each frame in it is charged.
///
/// **The charges are taken once, where a frame enters.** A copy's byte ceiling
/// is only a ceiling if it is known per frame: measuring the window at each
/// drop would serialize what the drop is about to throw away, and measuring
/// the history at each read is the transcript's own cost. So a frame is
/// charged as it is pushed, [`CONVERSATION_CAP_BYTES`] past which the drop
/// runs before the push, and what a seed keeps is what its cut charged on the
/// way in.
#[derive(Default)]
pub struct Window {
    messages: Vec<Message>,
    /// What each message is charged while held: its wire bytes plus
    /// [`MESSAGE_OVERHEAD_BYTES`], one entry per message.
    sizes: Vec<usize>,
    /// The running total of `sizes`, so a push never walks the window.
    bytes: usize,
    /// Where the newest turn's opening frame sits in `messages`, `None` when
    /// the window holds no opening frame for it - either a cut dropped it or
    /// the scan named none.
    ///
    /// **It is how a drop tells the newest turn's counters from older ones**:
    /// a cut at a turn's first frame takes settled turns, whose counters no
    /// page owes, while a cut inside the newest turn owes every counter after
    /// its opening. **No opening frame means the whole window is one turn**,
    /// so every dropped counter from its front belongs to that turn.
    newest_open: Option<usize>,
}

impl Window {
    /// A window holding nothing.
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// The window's own weight, as the byte ceiling counts it.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// One frame the session emitted, and what the ceilings shed for it.
    ///
    /// **Before the push, so the drop pays for the room it makes.** After it,
    /// this one frame is what tips the store into a doubling the drop is about
    /// to throw away. `opened` says the frame starts a turn, which is what
    /// tells the cut where the newest turn begins.
    pub fn push(&mut self, message: Message, opened: bool) -> Shed {
        self.push_with(message, opened, WINDOW)
    }

    /// Take everything `other` holds onto this window's end.
    ///
    /// **Not re-cut.** What a fold took out plus what arrived while it ran, so
    /// until the next push sheds them a merged window may sit past a ceiling's
    /// slack by whatever the fold's run carried - the split the fold has always
    /// had, and the push that follows it is what brings the ceilings back.
    pub fn append(&mut self, other: &mut Window) {
        let base = self.messages.len();
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.messages.append(&mut other.messages);
        self.sizes.append(&mut other.sizes);
        other.bytes = 0;
        // The tail's openings were read off the stream, so its own answer is
        // exact; it is only its position that moves.
        if let Some(at) = other.newest_open {
            self.newest_open = Some(base + at);
        }
        // The donor is left empty, so its own answer must be too.
        other.newest_open = None;
    }

    /// Fold a cut's thinking debt into the first counter the newest turn still
    /// carries.
    ///
    /// **A handover has no page to fold into.** A resume hands the window to
    /// the update stream, so the debt rides the frames rather than a serve:
    /// the first counter the newest turn carries absorbs it, and every reader
    /// of the handover sums the whole turn.
    pub fn carry_thinking(&mut self, shed: Shed) {
        if shed.thinking == 0 {
            return;
        }
        let from = self.newest_open.unwrap_or(0);
        let Some(at) =
            self.messages[from..].iter().position(|message| turn_counter(message).is_some())
        else {
            return;
        };
        if let Message::ThinkingTokens { estimated_tokens_delta, .. } =
            &mut self.messages[from + at]
        {
            *estimated_tokens_delta += shed_tokens_as_delta(shed.thinking);
        }
    }

    /// The newest window of `history`, as a copy to keep or hand over, and what
    /// the cut shed.
    ///
    /// **Taken from the slice rather than cloned whole and cut**, which is the
    /// difference between a window-sized allocation and a transcript-sized
    /// one: what a connect hands over is the whole conversation, and the copy
    /// that keeps it wants the tail. **And nothing older than the ceilings is
    /// ever weighed**: the walk starts at the newest frame and stops once
    /// either ceiling's slack is spent, so a 2.8 GB read pays a window's worth
    /// of measuring rather than a transcript's.
    ///
    /// The openings are the exception to the measure's stop: a scan from the
    /// history's own start is the only exact answer, and it weighs nothing.
    pub fn tail_of(history: &[Message]) -> (Window, Shed) {
        Self::tail_of_with(history, WINDOW)
    }

    /// A frame on the end, charged once, dropping first when a ceiling is
    /// already passed - the whole cut, drivable at a smaller ceiling.
    fn push_with(&mut self, message: Message, opened: bool, budget: Budget) -> Shed {
        let shed = if self.messages.len() >= budget.count + budget.count_slack
            || self.bytes >= budget.bytes + budget.byte_slack
        {
            self.drop_with(budget)
        } else {
            Shed::default()
        };
        let size = held_bytes(&message);
        self.bytes = self.bytes.saturating_add(size);
        self.sizes.push(size);
        self.messages.push(message);
        if opened {
            self.newest_open = Some(self.messages.len() - 1);
        }
        shed
    }

    /// Drop the oldest messages until the window is back inside the ceilings,
    /// and report what went.
    ///
    /// **A fresh allocation rather than a `drain`**, because a `Vec` keeps the
    /// store it grew to: the point of the cap is that a copy stops holding the
    /// backing store of a conversation it no longer has, and a drain would
    /// leave it holding all of it with a window's worth of messages in front.
    fn drop_with(&mut self, budget: Budget) -> Shed {
        let front = front_of(&self.messages, &self.sizes, 0, budget);
        if front == 0 {
            return Shed::default();
        }
        // The debt is only the newest turn's: a cut at or before its opening
        // takes settled turns, whose counters no page owes.
        let thinking = match self.newest_open {
            Some(at) if front <= at => 0,
            Some(at) => thinking_in(&self.messages[at..front]),
            None => thinking_in(&self.messages[..front]),
        };
        let taken = std::mem::take(&mut self.messages);
        let taken_sizes = std::mem::take(&mut self.sizes);
        // Sized for the slack as well, so the frames that refill it do not
        // double the store on the way back up.
        let mut kept: Vec<Message> = Vec::with_capacity(CONVERSATION_CAP + CONVERSATION_SLACK);
        kept.extend(taken.into_iter().skip(front));
        let mut kept_sizes: Vec<usize> = Vec::with_capacity(CONVERSATION_CAP + CONVERSATION_SLACK);
        kept_sizes.extend(taken_sizes.into_iter().skip(front));
        self.bytes = kept_sizes.iter().sum();
        self.messages = kept;
        self.sizes = kept_sizes;
        self.newest_open = self.newest_open.and_then(|at| at.checked_sub(front));
        Shed { frames: front, thinking }
    }

    /// [`Self::tail_of`]'s body, at a ceiling a caller names.
    ///
    /// `sizes` covers `history[measured_from..]`: what the walk weighed, which
    /// is the newest frames up to whichever ceiling stopped it.
    fn tail_of_with(history: &[Message], budget: Budget) -> (Window, Shed) {
        let mut sizes_newest_first: Vec<usize> = Vec::new();
        let mut bytes = 0usize;
        for message in history.iter().rev() {
            if sizes_newest_first.len() >= budget.count + budget.count_slack {
                break;
            }
            let size = held_bytes(message);
            bytes = bytes.saturating_add(size);
            sizes_newest_first.push(size);
            if bytes > budget.bytes + budget.byte_slack {
                break;
            }
        }
        let measured_from = history.len() - sizes_newest_first.len();
        let mut sizes = sizes_newest_first;
        sizes.reverse();
        let front = front_of(history, &sizes, measured_from, budget);
        let kept_sizes = sizes[(front - measured_from)..].to_vec();
        let mut scan = crate::conversation_turns::TurnScan::default();
        let mut newest_open = None;
        for (at, message) in history.iter().enumerate() {
            if crate::conversation_turns::opens_for_debt(&mut scan, message) {
                newest_open = Some(at);
            }
        }
        let thinking = match newest_open {
            Some(at) if front <= at => 0,
            Some(at) => thinking_in(&history[at..front]),
            None => thinking_in(&history[..front]),
        };
        let kept_open = newest_open.and_then(|at| at.checked_sub(front));
        let window = Window {
            bytes: kept_sizes.iter().sum(),
            sizes: kept_sizes,
            messages: history[front..].to_vec(),
            newest_open: kept_open,
        };
        (window, Shed { frames: front, thinking })
    }
}

/// The thinking growth a run of frames stands for: the sum of the deltas on
/// the turn's own counters among them.
fn thinking_in(messages: &[Message]) -> i64 {
    messages.iter().filter_map(turn_counter).sum()
}

/// The growth a frame stands for when it is the turn's own thinking counter,
/// not a dispatched sub-agent's.
///
/// **The same guard `compact_counters` keeps**: a sub-agent's counters belong
/// to the subagents surface, and adding them to the turn's debt would put
/// them on the parent's figure.
fn turn_counter(message: &Message) -> Option<i64> {
    let Message::ThinkingTokens { estimated_tokens_delta, extras, .. } = message else {
        return None;
    };
    let dispatched =
        crate::conversation_turns::stamped_parent(extras).is_some_and(|id| !id.trim().is_empty());
    (!dispatched).then_some(delta_as_tokens(*estimated_tokens_delta))
}

/// The counter delta as the window's integer token debt.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the window keeps an integer token debt; a fractional estimate truncates"
)]
fn delta_as_tokens(delta: f64) -> i64 {
    delta as i64
}

/// The shed token debt as a counter delta.
#[allow(
    clippy::cast_precision_loss,
    reason = "token debts are integer counts well inside f64's exact range"
)]
fn shed_tokens_as_delta(tokens: i64) -> f64 {
    tokens as f64
}

/// What a held frame is charged: its wire bytes plus the fixed per-message
/// overhead, which is what the window keeps and the budget counts.
fn held_bytes(message: &Message) -> usize {
    wire_bytes(message).saturating_add(MESSAGE_OVERHEAD_BYTES)
}

/// What a frame weighs on the wire: its JSON, which is what a page carries.
///
/// A `Message` serializes by construction - every shape crossed to get here -
/// so a short count is a frame that cannot cross either way, and it stays as
/// the count it reached rather than failing the frame around it. **It cannot
/// fail today**: `Counted` returns `Ok` from every write unconditionally, and
/// no reachable `Serialize` impl returns `Err` - `Message` and `ContentBlock`
/// hand-write theirs - so this is a recorded guard rather than a live path,
/// and an arm that fired would undercount one frame, not wedge the copy.
pub(crate) fn wire_bytes(message: &Message) -> usize {
    let mut sink = Counted(0);
    serde_json::to_writer(&mut sink, message).map_or(sink.0, |()| sink.0)
}

/// A writer that only counts, so weighing a frame does not allocate a copy of
/// it.
struct Counted(usize);

impl std::io::Write for Counted {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Where the window's front moves to in `messages`: the first frame of the
/// oldest turn it keeps.
///
/// **The window ends at the end of a turn, so its front is a turn's first
/// frame.** `line` is where a count-based cut would land - `len` less the cap -
/// and the front is the first turn open at or above it, which keeps the window
/// whole turns and can come in slightly under the cap. The byte ceiling lands
/// the same way: its own line is the first frame whose tail weighs no more
/// than the ceiling, and the cut is made at whichever line reaches later, so
/// what a drop leaves is inside both ceilings or a turn short of the later one.
/// (A copy grows toward a ceiling's slack again between drops, and the append
/// at its edge rides one frame past before the next push checks - the shape the
/// count alone has always had.)
///
/// **A turn crossing the line rides into the slack.** The newest turn holds
/// the newest frames, so a window cannot drop it: when it alone is longer than
/// the cap, the window keeps it whole up to the cap's slack rather than cutting
/// inside it - and only when that single turn alone would push the window past
/// the slack is the cut made inside it, the one case with no whole turn to land
/// on. [`crate::conversation_turns`] answers where the turns open, and the walk
/// stops at the first one at or above the line.
///
/// **The window is never left empty.** A single frame heavier than the whole
/// byte budget keeps the window at that one frame rather than at none: the
/// newest frame cannot be dropped - a page would open on nothing - and the
/// appends that follow shed it as soon as the tail fits again.
///
/// `sizes` is what each frame of `history[measured_from..]` weighs; nothing
/// older than that was measured, and nothing older than it can be kept (the
/// ceilings that would reach further back are inside the measure's own stop).
fn front_of(messages: &[Message], sizes: &[usize], measured_from: usize, budget: Budget) -> usize {
    let count_line = messages.len().saturating_sub(budget.count);
    let byte_line = measured_from + line_by_bytes(sizes, budget.bytes);
    let line = count_line.max(byte_line).min(messages.len().saturating_sub(1));
    if line == 0 {
        return 0;
    }
    let mut scan = crate::conversation_turns::TurnScan::default();
    let mut newest = None;
    for (at, message) in messages.iter().enumerate() {
        if scan.opens(message) {
            if at >= line {
                return at;
            }
            newest = Some(at);
        }
    }
    match newest {
        Some(at)
            if messages.len() - at <= budget.count + budget.count_slack
                && at >= measured_from
                && weighted_from(sizes, at - measured_from) <= budget.bytes + budget.byte_slack =>
        {
            at
        }
        // No turn THE SCAN CAN NAME leaves the window inside the slack: either
        // none opens at or above the line, or the newest one it names is
        // further back than the slack. The fold can still hold a head there -
        // a queued prompt opens a turn at it and this cannot read one - and
        // the count's own cut is what is left, inside whichever turn holds it.
        //
        // `at < measured_from` is the same answer: the newest turn opened
        // below everything the walk weighed, so it alone is heavier than the
        // ceiling's slack and cannot ride.
        _ => line,
    }
}

/// The first frame of `sizes` whose tail weighs no more than `cap`.
///
/// The walk runs from the end and stops at the frame that tips the cap, so a
/// frame's own size is never summed past what the cut could keep.
fn line_by_bytes(sizes: &[usize], cap: usize) -> usize {
    let mut acc = 0usize;
    for (at, size) in sizes.iter().enumerate().rev() {
        acc = acc.saturating_add(*size);
        if acc > cap {
            return at + 1;
        }
    }
    0
}

/// What `sizes[from..]` weighs together.
fn weighted_from(sizes: &[usize], from: usize) -> usize {
    sizes[from..].iter().sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_frame(at: usize) -> Message {
        a_said(&format!("frame {at}"))
    }

    /// A user row carrying `text`.
    fn a_said(text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": text},
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
        }))
        .expect("a user frame")
    }

    fn said(message: &Message) -> String {
        let Message::User { message, .. } = message else {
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

    /// A user row carrying a queued prompt, which the fold opens a turn at.
    fn a_queued(text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "queued_command", "prompt": text}],
            },
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
        }))
        .expect("a user frame")
    }

    /// A frame inside a turn: a result answering the turn's own call, which
    /// the fold draws no turn of its own from.
    fn a_work_frame(at: usize, within: usize) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": format!("tu{at}-{within}"),
                    "content": "ok",
                }],
            },
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
        }))
        .expect("a user frame")
    }

    /// One thinking-token counter, with a cumulative absolute that is not its
    /// delta - so summing the wrong field fails.
    fn a_counter(at: usize, delta: i64) -> Message {
        let absolute = at.saturating_add(1) * usize::try_from(delta).expect("a positive delta");
        serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "thinking_tokens",
            "estimated_tokens": absolute,
            "estimated_tokens_delta": delta,
            "uuid": format!("t-{at}"),
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
        }))
        .expect("a counter frame")
    }

    /// The frame that ends a turn.
    fn a_result() -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "result",
            "subtype": "success",
            "uuid": "r-1",
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
            "is_error": false,
            "num_turns": 1,
            "duration_ms": 12,
            "duration_api_ms": 9,
        }))
        .expect("a result frame")
    }

    /// `turns` turns of `frames_each` frames: the user row that opens one,
    /// then frames that belong to it and open none of their own.
    fn a_history_of(turns: usize, frames_each: usize) -> Vec<Message> {
        let mut messages = Vec::with_capacity(turns * frames_each);
        for at in 0..turns {
            messages.push(a_said(&format!("turn {at}")));
            for within in 1..frames_each {
                messages.push(a_work_frame(at, within));
            }
        }
        messages
    }

    fn opens_a_turn(message: &Message) -> bool {
        crate::conversation_turns::TurnScan::default().opens(message)
    }

    /// A ceiling a fixture can reach: the shape of the shipped pair, at
    /// numbers a test's history can cross.
    fn a_small_ceiling() -> Budget {
        Budget { count: 8, count_slack: 2, bytes: 300, byte_slack: 60 }
    }

    /// **The window's front is a turn's first frame.** The frame the cap's own
    /// count would land on is inside a turn, so the drop walks up to the next
    /// turn and the window comes in under the cap.
    #[test]
    fn the_drop_lands_on_the_first_turn_at_or_above_the_line() {
        let mut messages = a_history_of(1_666, 3);
        messages.extend((0..2).map(|within| a_work_frame(9_999, within)));
        assert_eq!(
            messages.len(),
            CONVERSATION_CAP + CONVERSATION_SLACK,
            "precondition: the list is at the slack's edge, where an append drops",
        );

        let (window, dropped) = Window::tail_of(&messages);

        assert_eq!(
            dropped.frames, 1_002,
            "the drop passes the count it had to shed to land on a turn's first frame",
        );
        assert_eq!(
            window.len(),
            3_998,
            "and the window it leaves is whole turns at or under the cap",
        );
        assert!(window.len() <= CONVERSATION_CAP, "never over the cap");
        assert_eq!(
            said(&window.messages()[0]),
            "turn 334",
            "the oldest kept opens the window's oldest turn"
        );
        assert!(
            opens_a_turn(&window.messages()[0]),
            "the frame the window starts on opens a turn, not the one the count landed in",
        );
    }

    /// A single turn crossing the line rides into the slack: the newest turn
    /// holds the newest frames and cannot be dropped, so a window that would
    /// cut inside it keeps it whole up toward the cap's slack instead.
    #[test]
    fn a_turn_crossing_the_line_rides_into_the_slack() {
        let mut messages = a_history_of(125, 4);
        messages.extend(a_history_of(1, 4_501));
        assert_eq!(messages.len(), 5_001, "precondition: one turn alone reaches over the cap");

        let (window, dropped) = Window::tail_of(&messages);

        assert_eq!(dropped.frames, 500, "the crossing turn is kept whole");
        assert_eq!(
            window.len(),
            4_501,
            "so the window rides over the cap rather than being cut inside the turn",
        );
        assert!(window.len() <= CONVERSATION_CAP + CONVERSATION_SLACK, "and stays in the slack");
        assert_eq!(said(&window.messages()[0]), "turn 0", "the window is that one turn");
    }

    /// **And a turn larger than the slack is cut inside, which is the one case
    /// with no whole turn to land on.** Keeping it would push the window past
    /// the slack the cap bounds it by; the newest turn alone is longer than
    /// that, so the cut is made inside it.
    #[test]
    fn a_turn_larger_than_the_slack_is_cut_inside() {
        let mut messages = a_history_of(125, 4);
        messages.extend(a_history_of(1, 5_500));
        assert_eq!(messages.len(), 6_000, "precondition: one turn is longer than the cap's slack");

        let (window, dropped) = Window::tail_of(&messages);

        assert_eq!(dropped.frames, 2_000, "the cut is the count the cap holds");
        assert_eq!(window.len(), CONVERSATION_CAP, "and the window comes out at the cap");
        assert!(
            !opens_a_turn(&window.messages()[0]),
            "inside the turn, which is the only option when a single turn alone exceeds the slack",
        );
    }

    /// **A cut inside a turn reports the counters it took.** The debt is the
    /// newest turn's own counters, not the settled turn's before it, and a
    /// cut at a turn's first frame owes nothing.
    #[test]
    fn a_cut_inside_a_turn_reports_the_thinking_it_took() {
        let mut history = vec![a_said("settled"), a_counter(1, 5), a_result(), a_said("running")];
        for at in 0..10 {
            history.push(a_counter(at + 10, 3));
        }

        let inside = Budget { count: 5, count_slack: 0, bytes: usize::MAX, byte_slack: 0 };
        let (_, shed) = Window::tail_of_with(&history, inside);
        assert_eq!(shed.frames, 9, "the cut passes the settled turn and the running head");
        assert_eq!(shed.thinking, 15, "only the running turn's dropped counters count");

        let boundary = Budget { count: 11, count_slack: 0, bytes: usize::MAX, byte_slack: 0 };
        let (_, shed) = Window::tail_of_with(&history, boundary);
        assert_eq!(shed.frames, 3, "the cut lands on the running turn's first frame");
        assert_eq!(shed.thinking, 0, "a cut at a turn's first frame owes nothing");
    }

    /// **An append carries the tail's newest opening onto the head.** The fold
    /// hands over the frames that arrived while it ran, and a turn opened in
    /// them is the newest turn the drop must attribute to.
    #[test]
    fn an_append_carries_the_tails_newest_opening() {
        let ceiling = Budget { count: 8, count_slack: 2, bytes: usize::MAX, byte_slack: 0 };
        let mut head = Window::empty();
        let opening = a_said("head");
        let opened = opens_a_turn(&opening);
        head.push_with(opening, opened, ceiling);
        assert_eq!(head.newest_open, Some(0), "precondition: the head's own opening");

        let mut tail = Window::empty();
        let frame = a_work_frame(1, 1);
        let opened = opens_a_turn(&frame);
        tail.push_with(frame, opened, ceiling);
        head.append(&mut tail);
        assert_eq!(head.newest_open, Some(0), "a tail with no opening leaves the head's answer");
        assert_eq!(tail.newest_open, None, "and the donor is left empty");

        let mut tail = Window::empty();
        let opening = a_said("tail");
        let opened = opens_a_turn(&opening);
        tail.push_with(opening, opened, ceiling);
        let at = head.len();
        head.append(&mut tail);
        assert_eq!(head.newest_open, Some(at), "a tail's opening becomes the newest turn's");
    }

    /// **A head the scan cannot read leaves the count's own cut, deliberately.**
    /// A queued prompt opens a turn in the fold, and the window's scan cannot
    /// see the card that decides whether it does - so a queued prompt at or
    /// above the line is a head the fold has and the scan does not. When the
    /// newest frame the scan CAN name is further back than the slack, the cut
    /// falls at the count and starts inside whatever turn holds it, which is
    /// the one thing the window's front is otherwise never allowed to do. That
    /// is what the pre-window cut did everywhere, and no real conversation
    /// measured has reached it.
    #[test]
    fn a_head_the_scan_cannot_name_leaves_the_count_cut() {
        let mut messages = vec![a_said("the only head the scan can name")];
        messages.extend((0..1_999).map(|within| a_work_frame(9_999, within)));
        messages.push(a_queued("a head the scan cannot read"));
        messages.extend((2_001..5_001).map(|within| a_work_frame(9_998, within)));
        assert_eq!(messages.len(), 5_001, "precondition: one queued head sits above the line");

        let (window, dropped) = Window::tail_of(&messages);

        assert_eq!(
            dropped.frames, 1_001,
            "the cut is the count the cap holds, not a turn's first frame"
        );
        assert_eq!(window.len(), CONVERSATION_CAP, "and the window comes out at the cap");
        assert!(
            !opens_a_turn(&window.messages()[0]),
            "inside the turn the fold opened at the head the scan could name, because the head \
             above the line is a queued prompt it cannot read",
        );
    }

    /// The cut never starts on a frame the window's scan leaves alone: it
    /// steps over every one of them, so the window's first frame is a frame
    /// the fold opens a turn at.
    ///
    /// The run below is what the scan cannot name - a delivery's envelope row,
    /// which the fold opens a turn at, and a queued prompt - so the cut has to
    /// step past all of them.
    #[test]
    fn a_frame_the_scan_leaves_alone_is_never_the_cut() {
        let mut messages = a_history_of(333, 3);
        // The run of frames the scan leaves alone: a delivery's envelope row,
        // which the fold opens a turn at, and the queued prompt after them.
        messages
            .extend((0..4).map(|at| a_said(&format!("[Gotify - app 'x', priority 1]\n\n{at}"))));
        messages.push(
            serde_json::from_value(serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{"type": "queued_command", "prompt": "and this one"}],
                },
                "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
            }))
            .expect("a user frame"),
        );
        messages.extend(a_history_of(1_332, 3));
        assert_eq!(
            messages.len(),
            CONVERSATION_CAP + CONVERSATION_SLACK,
            "precondition: the line lands inside the run of frames that open no turn",
        );

        let (window, dropped) = Window::tail_of(&messages);

        assert_eq!(dropped.frames, 1_004, "the cut passes every frame the scan leaves alone");
        assert!(
            opens_a_turn(&window.messages()[0]),
            "and the window starts on a turn's own first frame"
        );
    }

    /// The cap keeps the newest and reports what it dropped.
    #[test]
    fn a_copy_past_the_cap_drops_its_oldest_messages() {
        let at_cap: Vec<Message> = (0..CONVERSATION_CAP).map(a_frame).collect();
        assert_eq!(Window::tail_of(&at_cap).1.frames, 0, "a copy at the cap is left alone");

        let messages: Vec<Message> =
            (0..CONVERSATION_CAP + CONVERSATION_SLACK).map(a_frame).collect();
        let (window, dropped) = Window::tail_of(&messages);

        assert_eq!(
            dropped.frames, CONVERSATION_SLACK,
            "the drop keeps the cap and reports the rest"
        );
        assert_eq!(
            window.len(),
            CONVERSATION_CAP,
            "and what it left is the cap's worth of messages",
        );
        assert_eq!(
            said(&window.messages()[0]),
            format!("frame {CONVERSATION_SLACK}"),
            "the oldest kept is the one the cap reaches back to",
        );
        assert_eq!(
            said(window.messages().last().expect("a newest")),
            format!("frame {}", CONVERSATION_CAP + CONVERSATION_SLACK - 1),
            "and the newest is the frame the copy ended on",
        );
    }

    /// **The store the drop frees is the point of it**, so this pins the shape
    /// rather than the length: a `drain` trims to the cap and keeps the
    /// transcript's buffer under it.
    #[test]
    fn a_copy_over_the_cap_is_held_in_a_window_sized_store() {
        let messages: Vec<Message> = (0..CONVERSATION_CAP * 4).map(a_frame).collect();

        let (window, _) = Window::tail_of(&messages);

        assert_eq!(window.len(), CONVERSATION_CAP, "the drop still keeps the cap");
        assert!(
            window.messages.capacity() <= CONVERSATION_CAP + CONVERSATION_SLACK,
            "the store it left is the window's rather than the history's: capacity for {} \
             messages over a history of {}",
            window.messages.capacity(),
            CONVERSATION_CAP * 4,
        );
    }

    /// A history anywhere near the cap is taken whole, and one over it loses
    /// only its front.
    #[test]
    fn the_tail_is_the_newest_window_and_nothing_else() {
        let short: Vec<Message> = (0..10).map(a_frame).collect();
        assert_eq!(Window::tail_of(&short).0.len(), 10, "a history under the cap is kept whole");

        let long: Vec<Message> = (0..CONVERSATION_CAP * 2).map(a_frame).collect();
        let (window, dropped) = Window::tail_of(&long);
        assert_eq!(window.len(), CONVERSATION_CAP, "an over-long history is taken as a window");
        assert_eq!(dropped.frames, CONVERSATION_CAP, "and the front it left is reported");
        assert_eq!(
            said(&window.messages()[0]),
            format!("frame {CONVERSATION_CAP}"),
            "and the window is the newest one",
        );
        assert_eq!(
            said(window.messages().last().expect("a newest")),
            format!("frame {}", CONVERSATION_CAP * 2 - 1),
            "ending on the history's own last frame",
        );
    }

    /// **A frame is weighed as the JSON a page carries it as**, which is the
    /// base the held charge is built on: the measured weight of anything else
    /// (a `Value`, an estimate) would be a ceiling over a number nothing pays.
    #[test]
    fn a_frame_is_weighed_as_the_json_it_crosses_as() {
        for message in [a_said("hello"), a_work_frame(1, 1), a_queued("queued")] {
            assert_eq!(
                wire_bytes(&message),
                serde_json::to_vec(&message).expect("a frame encodes").len(),
                "the weight is the frame's own JSON: {message:?}",
            );
        }
    }

    /// **A held message is charged its wire plus the fixed overhead.** The
    /// window and the budget count the memory a copy keeps, and a small row's
    /// structs, envelopes and rendered spans cost more than its JSON - the
    /// part a wire-only count left out, which is why a seat of small messages
    /// used to read at a fraction of its heap.
    #[test]
    fn a_small_message_is_charged_its_overhead_beyond_the_wire() {
        let message = a_said("a small row");
        let wire = wire_bytes(&message);
        assert!(wire < MESSAGE_OVERHEAD_BYTES, "precondition: a row small against the charge");

        let (window, _) = Window::tail_of(std::slice::from_ref(&message));
        assert_eq!(
            window.bytes(),
            wire + MESSAGE_OVERHEAD_BYTES,
            "the window charges the wire plus the fixed per-message overhead",
        );

        let opened = opens_a_turn(&message);
        let mut pushed = Window::empty();
        pushed.push(message, opened);
        assert_eq!(pushed.bytes(), wire + MESSAGE_OVERHEAD_BYTES, "and so does an append");
    }

    /// **A heavy frame is charged almost exactly its wire.** The overhead is
    /// fixed per message, so a seat of multi-kilobyte frames keeps the ~1.0x
    /// relation the scratch measurement fitted; only small messages move far
    /// from their wire.
    #[test]
    fn a_big_text_message_is_charged_close_to_its_wire() {
        let message = a_said(&"x".repeat(16_000));
        let wire = wire_bytes(&message);

        let (window, _) = Window::tail_of(std::slice::from_ref(&message));

        assert_eq!(window.bytes(), wire + MESSAGE_OVERHEAD_BYTES, "the same fixed charge");
        assert!(
            window.bytes() * 10 <= wire * 11,
            "a 16 KB frame stays within a tenth of its wire: {} over {wire}",
            window.bytes(),
        );
    }

    /// The shipped ceilings are the budget the window actually consults - a
    /// wiring that named the count cap where the byte cap belongs would type
    /// check and silently uncap the bytes.
    #[test]
    fn the_shipped_budget_is_the_shipped_ceilings() {
        assert_eq!(WINDOW.count, CONVERSATION_CAP);
        assert_eq!(WINDOW.count_slack, CONVERSATION_SLACK);
        assert_eq!(WINDOW.bytes, CONVERSATION_CAP_BYTES);
        assert_eq!(WINDOW.byte_slack, CONVERSATION_SLACK_BYTES);
    }

    /// **The byte ceiling binds where the count never could.** A history well
    /// under the count cap but over the byte ceiling keeps only the newest
    /// frames that fit, landing on a turn's first frame like the count's own
    /// cut does.
    #[test]
    fn the_byte_ceiling_binds_under_the_count_cap() {
        let messages = a_history_of(10, 2);
        let sizes = vec![100usize; messages.len()];
        let ceiling = a_small_ceiling();

        let front = front_of(&messages, &sizes, 0, ceiling);

        assert_eq!(front, 18, "the newest two frames are what the byte ceiling fits");
        assert_eq!(
            weighted_from(&sizes, front),
            200,
            "and the count cap had nothing to say here: it would have kept eight",
        );
        assert!(opens_a_turn(&messages[front]), "landed on a turn's own first frame");
    }

    /// The count still takes the cut when it is the lighter ceiling, and the
    /// byte ceiling whatever a fixture makes it: the two lines compose, and
    /// the later one wins.
    #[test]
    fn the_later_ceiling_takes_the_cut() {
        let messages = a_history_of(50, 2);
        let ceiling = a_small_ceiling();

        let by_count = front_of(&messages, &vec![1usize; messages.len()], 0, ceiling);
        assert_eq!(by_count, messages.len() - 8, "small frames leave the count cap to bind");

        let by_bytes = front_of(&messages, &vec![100usize; messages.len()], 0, ceiling);
        assert_eq!(by_bytes, messages.len() - 2, "heavy ones leave the byte ceiling to bind");
        assert!(
            opens_a_turn(&messages[by_bytes]),
            "and the byte's cut lands on a turn's own first frame too",
        );
    }

    /// **A turn crossing the byte line rides into the byte slack**, the way a
    /// crossing turn rides the count's: the newest turn holds the newest
    /// frames, so a window that would cut inside it keeps it whole up to the
    /// ceiling's slack.
    #[test]
    fn a_turn_crossing_the_byte_line_rides_into_the_byte_slack() {
        let messages = a_history_of(3, 5);
        // The newest turn is frames 10..15; 350 bytes is over the 300 ceiling
        // but inside its slack.
        let mut sizes = vec![1usize; 10];
        sizes.extend([70usize; 5]);
        let ceiling = a_small_ceiling();

        let front = front_of(&messages, &sizes, 0, ceiling);

        assert_eq!(front, 10, "the crossing turn is kept whole, over the ceiling rather than cut");
        assert_eq!(weighted_from(&sizes, front), 350, "and the window is that one turn");
    }

    /// **A turn heavier than the byte ceiling's slack is cut inside**, and the
    /// count's own slack is not what decides it: a turn inside the count's
    /// slack but past the byte's cannot ride, or the byte ceiling would be
    /// defeated by exactly the turns the seats it exists for run.
    #[test]
    fn a_turn_past_the_byte_slack_is_cut_inside() {
        let messages = a_history_of(3, 5);
        // The newest turn is frames 10..15; 600 bytes is past the 300 ceiling
        // and past its slack.
        let mut sizes = vec![1usize; 10];
        sizes.extend([120usize; 5]);
        let ceiling = a_small_ceiling();

        let front = front_of(&messages, &sizes, 0, ceiling);

        assert_eq!(front, 13, "the cut is made inside the turn, at the byte ceiling's own line");
        assert!(
            !opens_a_turn(&messages[front]),
            "which the count's slack had nothing to say about",
        );
    }

    /// **A single frame heavier than the whole budget keeps the window at that
    /// one frame rather than at none.** A page opening on nothing is worse
    /// than a window one frame over: the appends that follow shed it as soon
    /// as the tail fits again.
    #[test]
    fn a_frame_heavier_than_the_whole_budget_stays_alone() {
        let messages = a_history_of(2, 2);
        let mut sizes = vec![10usize; messages.len()];
        *sizes.last_mut().expect("a newest") = 1_000;
        let ceiling = a_small_ceiling();

        let front = front_of(&messages, &sizes, 0, ceiling);

        assert_eq!(front, messages.len() - 1, "the newest frame is never dropped");
    }

    /// **A push past the byte ceiling drops before it, keeping the newest
    /// frames that fit.** The ceiling is consulted on the running total, so it
    /// binds between drops rather than only when the count's own slack runs
    /// out - which on a giant seat is where the window's weight lives.
    ///
    /// **The bound is the slack plus one frame.** The drop runs before the
    /// push, so the frame that finds the window at its edge rides past the
    /// slack before the next push checks - the same shape the count alone has.
    #[test]
    fn a_push_past_the_byte_ceiling_drops_the_oldest() {
        let ceiling = Budget { count: 1_000, count_slack: 100, bytes: 2_000, byte_slack: 500 };
        let frame = a_said(&"x".repeat(200));
        let charge = held_bytes(&frame);
        let mut window = Window::empty();
        for _ in 0..40 {
            let opened = opens_a_turn(&frame);
            window.push_with(frame.clone(), opened, ceiling);
        }

        let held: usize = window.messages().iter().map(held_bytes).sum();
        assert_eq!(window.bytes, held, "the running total is the window's own weight");
        assert!(
            window.bytes <= ceiling.bytes + ceiling.byte_slack + charge,
            "a push rides at most one frame past the ceiling's slack: {} bytes",
            window.bytes,
        );
        assert!(window.len() < 40, "so frames have been shed");
        assert_eq!(
            said(window.messages().last().expect("a newest")),
            "x".repeat(200),
            "and the newest frame is the one just pushed",
        );
    }

    /// **A seed weighs only what a cut could keep.** The walk starts at the
    /// newest frame and stops once a ceiling's slack is spent, so the frames
    /// above the stop are copied and sized while the ones below are neither -
    /// which is what makes a 2.8 GB read cost a window rather than a
    /// transcript.
    #[test]
    fn a_seed_keeps_what_the_ceilings_reach_and_no_more() {
        let messages = a_history_of(100, 1);
        let ceiling = Budget { count: 8, count_slack: 2, bytes: usize::MAX, byte_slack: 0 };

        let (window, dropped) = Window::tail_of_with(&messages, ceiling);

        assert_eq!(window.len(), 8, "the count cap is what the window keeps");
        assert_eq!(dropped.frames, 92, "and everything below the measure's stop is reported gone");
        assert_eq!(
            said(&window.messages()[0]),
            "turn 92",
            "the window is the newest turns, sized by the ceiling rather than the history",
        );
        assert_eq!(window.sizes.len(), window.len(), "every kept frame carries its weight");
        assert_eq!(window.bytes, window.sizes.iter().sum::<usize>(), "and the total is theirs");
    }

    /// **The push path weighs a frame once and keeps the weights aligned.**
    /// The drop rebuilds the window from what was measured, so a sizes vec out
    /// of step with the messages would make every later cut land on the wrong
    /// frame - after an append, after a drop, and after a merge.
    #[test]
    fn a_window_keeps_the_weights_aligned_with_the_messages() {
        let ceiling = Budget { count: 6, count_slack: 2, bytes: usize::MAX, byte_slack: 0 };
        let mut window = Window::empty();
        for at in 0..20 {
            let frame = a_frame(at);
            let opened = opens_a_turn(&frame);
            window.push_with(frame, opened, ceiling);
        }
        assert!(window.len() <= 8, "precondition: the count ceiling bound the window");

        let mut arrivals = Window::empty();
        for at in [100, 101] {
            let frame = a_frame(at);
            let opened = opens_a_turn(&frame);
            arrivals.push_with(frame, opened, ceiling);
        }
        window.append(&mut arrivals);

        assert_eq!(window.sizes.len(), window.messages().len(), "one weight per message");
        assert_eq!(
            window.sizes.clone(),
            window.messages().iter().map(held_bytes).collect::<Vec<_>>(),
            "each weight is that message's own charge",
        );
        assert_eq!(window.bytes, window.sizes.iter().sum::<usize>(), "and the total is theirs");
        assert!(arrivals.is_empty() && arrivals.bytes == 0, "the donor is left empty");
    }
}
