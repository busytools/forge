//! The narrow surface the terminal tools call: the seat's terminal, driven
//! by bytes and keys and read as text.
//!
//! The provider holds an `Arc<dyn TerminalFacade>`, so its tests drive a
//! `MockTerminalFacade` instead of a live PTY.

use crate::Key;
use async_trait::async_trait;
use forge_primitives::SessionSlot;
use forge_primitives::browser::HandOffEnding;
use forge_primitives::terminal::{TerminalExit, TerminalState};

#[cfg(any(test, feature = "testing"))]
use std::sync::Arc;

/// What `terminal__open` asks for.
#[derive(Clone, Debug, Default)]
pub struct OpenRequest {
    /// A command typed after the shell is ready.
    pub command: Option<String>,
    /// The cwd the terminal is first spawned in.
    pub cwd: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

/// What `terminal__open` answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenAnswer {
    pub id: u16,
    pub screen: String,
    pub cols: u16,
    pub rows: u16,
    pub shell: String,
    pub cwd: String,
}

/// What `terminal__read` answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadAnswer {
    pub text: String,
    pub cursor: u64,
    pub cols: u16,
    pub rows: u16,
    pub state: TerminalState,
    pub truncated: bool,
}

/// What `terminal__wait` waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitUntil {
    /// The running command finished. Exact through OSC 133; the heuristic
    /// falls back to a quiet prompt and says so in `state.source`.
    Exit,
    /// The screen has been quiet for the quiet window.
    Quiet,
    /// The screen contains this text.
    Pattern(String),
}

/// What `terminal__wait` answers.
///
/// When the wait deadline elapses while another terminal action holds the
/// seat gate, the final screen read is skipped: `text` is empty and `cursor`
/// is 0 rather than a real cursor position, while `matched` and `state` are
/// still answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitAnswer {
    /// Whether the wait condition arrived before the deadline; carried from
    /// the poll loop even when the final screen read was skipped.
    pub matched: bool,
    /// The screen text read after the wait, or empty when the screen was not
    /// read because the deadline elapsed while another action held the seat.
    pub text: String,
    /// The cursor paired with `text`, or 0 when the screen was not read.
    pub cursor: u64,
    /// The terminal's state at answer time; the classification still reads
    /// the last screen line when `text` was not read.
    pub state: TerminalState,
}

/// What `terminal__run` answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunAnswer {
    pub exit: Option<TerminalExit>,
    pub text: String,
    pub truncated: bool,
}

/// The agent's terminal, as one tool call sees it.
#[async_trait]
pub trait TerminalFacade: Send + Sync {
    async fn open(&self, seat: &SessionSlot, request: OpenRequest) -> Result<OpenAnswer, String>;

    async fn write(
        &self,
        seat: &SessionSlot,
        id: u16,
        text: Option<String>,
        keys: Vec<Key>,
    ) -> Result<TerminalState, String>;

    async fn read(
        &self,
        seat: &SessionSlot,
        id: u16,
        since: Option<u64>,
        max_lines: usize,
        max_bytes: usize,
    ) -> Result<ReadAnswer, String>;

    async fn wait(
        &self,
        seat: &SessionSlot,
        id: u16,
        until: WaitUntil,
        timeout_ms: u64,
    ) -> Result<WaitAnswer, String>;

    async fn resize(&self, seat: &SessionSlot, id: u16, cols: u16, rows: u16)
    -> Result<(), String>;

    async fn close(&self, seat: &SessionSlot, id: u16) -> Result<Option<TerminalExit>, String>;

    async fn hand_off(
        &self,
        seat: &SessionSlot,
        id: u16,
        reason: &str,
    ) -> Result<HandOffEnding, String>;

    async fn run(
        &self,
        seat: &SessionSlot,
        command: &str,
        cwd: Option<String>,
        timeout_ms: u64,
    ) -> Result<RunAnswer, String>;
}

/// One captured write: the terminal, the text and the keys.
#[cfg(any(test, feature = "testing"))]
type WriteCall = (u16, Option<String>, Vec<Key>);

/// One captured read: the terminal, the cursor and the two bounds.
#[cfg(any(test, feature = "testing"))]
type ReadCall = (u16, Option<u64>, usize, usize);

/// Mock for the tools' unit tests: captures what a call carried and answers
/// with a preloaded outcome.
#[cfg(any(test, feature = "testing"))]
pub struct MockTerminalFacade {
    pub opens: parking_lot::Mutex<Vec<OpenRequest>>,
    pub writes: parking_lot::Mutex<Vec<WriteCall>>,
    pub reads: parking_lot::Mutex<Vec<ReadCall>>,
    pub waits: parking_lot::Mutex<Vec<(u16, WaitUntil, u64)>>,
    pub resizes: parking_lot::Mutex<Vec<(u16, u16, u16)>>,
    pub closes: parking_lot::Mutex<Vec<u16>>,
    pub hand_offs: parking_lot::Mutex<Vec<(u16, String)>>,
    pub runs: parking_lot::Mutex<Vec<(String, Option<String>, u64)>>,
    pub seats: parking_lot::Mutex<Vec<SessionSlot>>,
    pub answer: parking_lot::Mutex<Result<OpenAnswer, String>>,
    pub state: parking_lot::Mutex<Result<TerminalState, String>>,
    pub read_answer: parking_lot::Mutex<Result<ReadAnswer, String>>,
    pub wait_answer: parking_lot::Mutex<Result<WaitAnswer, String>>,
    pub close_answer: parking_lot::Mutex<Result<Option<TerminalExit>, String>>,
    pub hand_off_answer: parking_lot::Mutex<Result<HandOffEnding, String>>,
    pub run_answer: parking_lot::Mutex<Result<RunAnswer, String>>,
}

#[cfg(any(test, feature = "testing"))]
impl MockTerminalFacade {
    pub fn new() -> Self {
        Self {
            opens: parking_lot::Mutex::new(Vec::new()),
            writes: parking_lot::Mutex::new(Vec::new()),
            reads: parking_lot::Mutex::new(Vec::new()),
            waits: parking_lot::Mutex::new(Vec::new()),
            resizes: parking_lot::Mutex::new(Vec::new()),
            closes: parking_lot::Mutex::new(Vec::new()),
            hand_offs: parking_lot::Mutex::new(Vec::new()),
            runs: parking_lot::Mutex::new(Vec::new()),
            seats: parking_lot::Mutex::new(Vec::new()),
            answer: parking_lot::Mutex::new(Ok(OpenAnswer {
                id: 1,
                screen: "$ ".to_owned(),
                cols: 120,
                rows: 30,
                shell: "/bin/zsh".to_owned(),
                cwd: "/tmp".to_owned(),
            })),
            state: parking_lot::Mutex::new(Ok(empty_state())),
            read_answer: parking_lot::Mutex::new(Ok(ReadAnswer {
                text: "hello".to_owned(),
                cursor: 1,
                cols: 120,
                rows: 30,
                state: empty_state(),
                truncated: false,
            })),
            wait_answer: parking_lot::Mutex::new(Ok(WaitAnswer {
                matched: true,
                text: "done".to_owned(),
                cursor: 2,
                state: empty_state(),
            })),
            close_answer: parking_lot::Mutex::new(Ok(Some(TerminalExit {
                code: Some(0),
                signal: None,
            }))),
            hand_off_answer: parking_lot::Mutex::new(Ok(HandOffEnding::Done)),
            run_answer: parking_lot::Mutex::new(Ok(RunAnswer {
                exit: Some(TerminalExit { code: Some(0), signal: None }),
                text: "ran".to_owned(),
                truncated: false,
            })),
        }
    }

    pub fn into_arc(self) -> Arc<dyn TerminalFacade> {
        Arc::new(self)
    }
}

#[cfg(any(test, feature = "testing"))]
impl Default for MockTerminalFacade {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "testing"))]
pub(crate) fn empty_state() -> TerminalState {
    TerminalState {
        running: false,
        exit: None,
        source: forge_primitives::terminal::TerminalSource::Heuristic,
    }
}

#[cfg(any(test, feature = "testing"))]
#[async_trait]
impl TerminalFacade for MockTerminalFacade {
    async fn open(&self, seat: &SessionSlot, request: OpenRequest) -> Result<OpenAnswer, String> {
        self.seats.lock().push(seat.clone());
        self.opens.lock().push(request);
        self.answer.lock().clone()
    }

    async fn write(
        &self,
        seat: &SessionSlot,
        id: u16,
        text: Option<String>,
        keys: Vec<Key>,
    ) -> Result<TerminalState, String> {
        self.seats.lock().push(seat.clone());
        self.writes.lock().push((id, text, keys));
        self.state.lock().clone()
    }

    async fn read(
        &self,
        seat: &SessionSlot,
        id: u16,
        since: Option<u64>,
        max_lines: usize,
        max_bytes: usize,
    ) -> Result<ReadAnswer, String> {
        self.seats.lock().push(seat.clone());
        self.reads.lock().push((id, since, max_lines, max_bytes));
        self.read_answer.lock().clone()
    }

    async fn wait(
        &self,
        seat: &SessionSlot,
        id: u16,
        until: WaitUntil,
        timeout_ms: u64,
    ) -> Result<WaitAnswer, String> {
        self.seats.lock().push(seat.clone());
        self.waits.lock().push((id, until, timeout_ms));
        self.wait_answer.lock().clone()
    }

    async fn resize(
        &self,
        seat: &SessionSlot,
        id: u16,
        cols: u16,
        rows: u16,
    ) -> Result<(), String> {
        self.seats.lock().push(seat.clone());
        self.resizes.lock().push((id, cols, rows));
        Ok(())
    }

    async fn close(&self, seat: &SessionSlot, id: u16) -> Result<Option<TerminalExit>, String> {
        self.seats.lock().push(seat.clone());
        self.closes.lock().push(id);
        self.close_answer.lock().clone()
    }

    async fn hand_off(
        &self,
        seat: &SessionSlot,
        id: u16,
        reason: &str,
    ) -> Result<HandOffEnding, String> {
        self.seats.lock().push(seat.clone());
        self.hand_offs.lock().push((id, reason.to_owned()));
        self.hand_off_answer.lock().clone()
    }

    async fn run(
        &self,
        seat: &SessionSlot,
        command: &str,
        cwd: Option<String>,
        timeout_ms: u64,
    ) -> Result<RunAnswer, String> {
        self.seats.lock().push(seat.clone());
        self.runs.lock().push((command.to_owned(), cwd, timeout_ms));
        self.run_answer.lock().clone()
    }
}
