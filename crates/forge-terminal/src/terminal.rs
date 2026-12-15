//! One terminal: the PTY, the screen model, the read loop and the small
//! interface a seat drives.
//!
//! **The event loop is forge's own.** `alacritty_terminal`'s `EventLoop`
//! reads the PTY internally and only reports `Wakeup`, so the raw bytes never
//! reach a listener - and the client's stream is exactly those bytes. This
//! module runs the same loop with the tap: poll, read, scan for OSC 133, send
//! the bytes on, parse them into `Term`, and write the terminal's own
//! responses back.
//!
//! **One thread per terminal.** The read loop owns the `Pty`; writes go
//! through a cloned master fd, and a resize is a message to the loop because
//! `TIOCSWINSZ` is the `Pty`'s to make.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use alacritty_terminal::event::{Event, EventListener, OnResize, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::tty::{self, ChildEvent, EventedPty, EventedReadWrite, Options, Shell};
use alacritty_terminal::vte::ansi::Processor;
use parking_lot::Mutex;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::sync::{broadcast, watch};

use crate::osc::Osc133;
use crate::parser;
use crate::screen::{self, ReadResult, Screen};
use crate::shell;
use crate::state::{self, ClassifyInput, Exit, State};

/// How long the screen must be quiet before the fallback reads it as a
/// prompt.
const QUIET: Duration = Duration::from_millis(150);

/// The most output one broadcast keeps for a viewer that is not reading.
const OUTPUT_BACKLOG: usize = 256;

/// How many times a nonblocking write retries before it gives up.
const WRITE_RETRIES: u32 = 100;

/// How long a `sudo -k` request waits for the terminal's in-session helper.
const SUDO_CLEAR_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the answer wait polls before probing the answer FIFO for EOF.
/// **macOS reports neither POLLHUP nor readability on a FIFO with no writer**,
/// so a closed helper is noticed by the short poll slice followed by a
/// non-blocking read rather than by poll's flags.
const SUDO_CLEAR_POLL_SLICE: Duration = Duration::from_millis(50);

/// The prefix of the sentinel line the sudo-clear helper writes after a
/// clear's status and stderr. **The line carries the request's nonce**, so a
/// sudo stderr line equal to the bare prefix cannot end the block early.
const SUDO_CLEAR_END: &str = "--forge-clear-end--";

/// The most stderr bytes kept from one failed clear.
const SUDO_CLEAR_STDERR_MAX: usize = 8 * 1024;

/// How long `mkfifo` may take to create the clear channel's FIFOs.
const MKFIFO_TIMEOUT: Duration = Duration::from_secs(2);

/// Distinguishes concurrent clear FIFO directories in one process.
static NEXT_SUDO_CLEAR: AtomicU64 = AtomicU64::new(0);

/// The smallest and largest size a terminal may take. Zero columns underflows
/// alacritty's grid arithmetic.
pub const MIN_COLS: u16 = 2;
pub const MAX_COLS: u16 = 500;
pub const MIN_ROWS: u16 = 2;
pub const MAX_ROWS: u16 = 300;

/// What a terminal is spawned with.
#[derive(Clone, Debug)]
pub struct TerminalConfig {
    /// The shell to run, e.g. `/bin/zsh`.
    pub shell: String,
    pub cwd: PathBuf,
    /// The seat's environment, exactly what its `claude` child gets.
    pub env: HashMap<String, String>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_lines: usize,
}

/// One chunk of the terminal's output, with its per-terminal sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputChunk {
    pub seq: u32,
    pub bytes: Vec<u8>,
}

/// Why a terminal could not be spawned or driven.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the terminal's PTY could not be opened: {0}")]
    Spawn(String),
    #[error("the terminal is closed")]
    Closed,
    #[error("the terminal's input could not be written: {0}")]
    Write(String),
    #[error(
        "{cols}x{rows} is outside the terminal's bounds ({MIN_COLS}..={MAX_COLS} columns, \
         {MIN_ROWS}..={MAX_ROWS} rows)"
    )]
    Resize { cols: u16, rows: u16 },
}

/// Why the terminal could not run a sudo-timestamp clear through its helper.
#[derive(Debug, thiserror::Error)]
pub enum SudoClearError {
    #[error("the terminal has no sudo-clear helper")]
    NoHelper,
    #[error("the sudo program path is not usable: {0}")]
    InvalidProgram(String),
    #[error("the terminal's sudo-clear helper could not be sent the request: {0}")]
    Request(String),
    #[error("{program} -k did not answer within {timeout:?}")]
    Timeout { program: String, timeout: Duration },
    #[error("the terminal's sudo-clear helper is gone")]
    HelperClosed,
    #[error("the terminal's shell is no longer running")]
    ShellExited,
    #[error("the terminal is closed")]
    Closed,
    #[error("{} -k exited with status {status}{}", program.display(), stderr_suffix(stderr))]
    Failed { program: PathBuf, status: i32, stderr: String },
    #[error("the terminal's sudo-clear answer could not be read: {0}")]
    Read(String),
}

/// The `: stderr` suffix of a failed clear, or nothing when sudo said nothing.
fn stderr_suffix(stderr: &str) -> String {
    if stderr.is_empty() { String::new() } else { format!(": {stderr}") }
}

/// One terminal.
pub struct Terminal {
    inner: Arc<Inner>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Whether the terminal started with its in-session sudo-clear helper.
    helper_started: bool,
    /// Why the terminal started without the helper, when it did.
    helper_error: Option<String>,
}

impl Terminal {
    /// Spawn a shell on a fresh PTY.
    pub fn spawn(config: &TerminalConfig) -> Result<Self, Error> {
        Self::spawn_inner(config, true)
    }

    /// [`Terminal::spawn`], with the sudo-clear helper optionally disabled so
    /// a test can prove the unwrapped shell still works.
    fn spawn_inner(config: &TerminalConfig, with_helper: bool) -> Result<Self, Error> {
        Self::spawn_with(config, with_helper, read_loop)
    }

    /// Spawn with the read thread's loop entry named by the caller, so a
    /// test can drive the real loop body with a substituted poll.
    fn spawn_with(
        config: &TerminalConfig,
        with_helper: bool,
        run: fn(Arc<Inner>, tty::Pty, std::sync::mpsc::Receiver<(u16, u16)>),
    ) -> Result<Self, Error> {
        // **A cwd the PTY cannot enter is refused, not ignored.** The child's
        // chdir failure is silent, which would run the shell in whatever
        // directory forge was launched from.
        let cwd = config.cwd.canonicalize().map_err(|error| {
            Error::Spawn(format!(
                "the terminal's cwd {} cannot be used: {error}",
                config.cwd.display()
            ))
        })?;
        if !cwd.is_dir() {
            return Err(Error::Spawn(format!(
                "the terminal's cwd {} is not a directory",
                cwd.display()
            )));
        }
        let shell_path = Path::new(&config.shell);
        if shell_path.is_absolute() && !shell::executable_file(shell_path) {
            return Err(Error::Spawn(format!(
                "the terminal's shell {} cannot be executed",
                config.shell
            )));
        }
        let plan = shell::plan(&config.shell, &config.env);
        let (sudo_clear, sudo_clear_unavailable) = if !with_helper {
            (None, Some("the sudo-clear helper was disabled for this terminal".to_owned()))
        } else if shell::sh_available() {
            match SudoClear::open() {
                Ok(channel) => (Some(Arc::new(Mutex::new(channel))), None),
                Err(error) => (None, Some(error)),
            }
        } else {
            (None, Some("the sudo-clear wrapper needs /bin/sh, which is not available".to_owned()))
        };
        let helper_started = sudo_clear.is_some();
        let helper_error = sudo_clear_unavailable;
        let (program, args) = match &sudo_clear {
            Some(channel) => {
                let clear = channel.lock();
                shell::wrapped_sudo_clear(&plan, clear.req_path(), clear.ack_path())
            }
            None => (plan.program.clone(), plan.args.clone()),
        };
        let options = Options {
            shell: Some(Shell::new(program, args)),
            working_directory: Some(cwd.clone()),
            drain_on_exit: true,
            env: plan.env.clone(),
        };
        let window = WindowSize {
            num_lines: config.rows,
            num_cols: config.cols,
            cell_width: 0,
            cell_height: 0,
        };
        let pty = tty::new(&options, window, 0).map_err(|error| Error::Spawn(error.to_string()))?;
        let writer = pty
            .file()
            .try_clone()
            .map_err(|error| Error::Spawn(format!("the master fd could not be cloned: {error}")))?;
        let child_pid = i32::try_from(pty.child().id()).unwrap_or(0);

        let events = Arc::new(Mutex::new(Vec::new()));
        let listener = Listener { events: Arc::clone(&events) };
        let term = Term::new(
            Config { scrolling_history: config.scrollback_lines, ..Default::default() },
            &Size { cols: usize::from(config.cols), rows: usize::from(config.rows) },
            listener,
        );
        let initial_lines = u64::try_from(term.grid().total_lines()).unwrap_or(0);
        let (output, _) = broadcast::channel(OUTPUT_BACKLOG);
        let (exit_tx, exit_rx) = watch::channel(false);
        let (state_tx, state_rx) =
            watch::channel(State { running: false, exit: None, source: state::Source::Heuristic });
        let (resize_tx, resize_rx) = std::sync::mpsc::channel();
        let inner = Arc::new(Inner {
            writer: Mutex::new(writer),
            term: FairMutex::new(term),
            events,
            osc: Mutex::new(Osc133::new()),
            output,
            state_tx,
            state_rx,
            exit_tx,
            exit_rx,
            // Chunks start at 1: a viewer's repaint sequence is `next - 1`,
            // so an unparsed terminal reports 0 and the first chunk still
            // lies above it.
            seq: AtomicU32::new(1),
            lines: AtomicU64::new(initial_lines),
            history: config.scrollback_lines,
            child_pid,
            closed: AtomicBool::new(false),
            reaped: Mutex::new(false),
            #[cfg(test)]
            kill_attempts: std::sync::atomic::AtomicUsize::new(0),
            alive: AtomicBool::new(true),
            cols: AtomicU16::new(config.cols),
            rows: AtomicU16::new(config.rows),
            shell: config.shell.clone(),
            cwd,
            sudo_clear: Mutex::new(sudo_clear),
            shim: plan.shim.clone(),
            last_output: Mutex::new(Instant::now()),
            shell_exit: Mutex::new(None),
            title: Mutex::new(String::new()),
            resize_tx,
        });
        tracing::debug!(
            event_name = "terminal_spawned",
            shell = %config.shell,
            cwd = %config.cwd.display(),
            cols = config.cols,
            rows = config.rows,
            pid = child_pid,
            "a terminal was spawned"
        );
        let thread = {
            let inner = Arc::clone(&inner);
            std::thread::Builder::new()
                .name("forge-terminal".to_owned())
                .spawn(move || run(inner, pty, resize_rx))
                .map_err(|error| {
                    Error::Spawn(format!("the read thread could not start: {error}"))
                })?
        };
        Ok(Self { inner, thread: Mutex::new(Some(thread)), helper_started, helper_error })
    }

    /// Type text as-is.
    pub fn write_text(&self, text: &str) -> Result<(), Error> {
        self.inner.write(text.as_bytes())
    }

    /// Type raw bytes as-is: a client's own keystrokes, which are already the
    /// bytes the PTY wants.
    pub fn write_bytes(&self, bytes: &[u8]) -> Result<(), Error> {
        self.inner.write(bytes)
    }

    /// Press named keys, in order.
    pub fn write_keys(&self, keys: &[crate::keys::Key]) -> Result<(), Error> {
        for key in keys {
            self.inner.write(key.bytes())?;
        }
        Ok(())
    }

    /// Resize the PTY and the model.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), Error> {
        if self.inner.closed.load(Ordering::Relaxed) {
            return Err(Error::Closed);
        }
        if !(MIN_COLS..=MAX_COLS).contains(&cols) || !(MIN_ROWS..=MAX_ROWS).contains(&rows) {
            return Err(Error::Resize { cols, rows });
        }
        {
            // **The model resizes here, not on the read loop.** A repaint
            // taken right after this call must already be laid out at the
            // new size, and the read cursor moves with the reflow.
            let mut term = self.inner.term.lock();
            let mut lines = self.inner.lines.load(Ordering::Relaxed);
            screen::resize(&mut term, usize::from(cols), usize::from(rows), &mut lines);
            self.inner.lines.store(lines, Ordering::Relaxed);
        }
        self.inner.cols.store(cols, Ordering::Relaxed);
        self.inner.rows.store(rows, Ordering::Relaxed);
        let _ = self.inner.resize_tx.send((cols, rows));
        Ok(())
    }

    /// End the terminal: kill the process group and let the loop finish.
    pub fn close(&self) {
        self.inner.close();
    }

    /// The visible screen as text.
    pub fn screen(&self) -> Screen {
        let term = self.inner.term.lock();
        screen::extract(&term)
    }

    /// A bounded read of the scrollback and the screen.
    pub fn read(&self, since: Option<u64>, max_lines: usize, max_bytes: usize) -> ReadResult {
        let term = self.inner.term.lock();
        let appended = self.inner.lines.load(Ordering::Relaxed);
        screen::read(&term, appended, since, max_lines, max_bytes)
    }

    /// The visible screen as a VT stream, with the sequence the next chunk
    /// will carry - both read under the term's lock, because the sequence is
    /// bumped under it after each parse. So every chunk below the sequence is
    /// already in the repaint, and no chunk at or above it is.
    pub fn repaint_and_seq(&self) -> (Vec<u8>, u32) {
        let term = self.inner.term.lock();
        (crate::repaint::repaint(&term), self.inner.seq.load(Ordering::Relaxed))
    }

    /// What the terminal is doing.
    pub fn state(&self) -> State {
        self.inner.state()
    }

    /// The output stream, from the next chunk.
    pub fn subscribe(&self) -> broadcast::Receiver<OutputChunk> {
        self.inner.output.subscribe()
    }

    /// The state stream, from the current value.
    pub fn state_stream(&self) -> watch::Receiver<State> {
        self.inner.state_rx.clone()
    }

    /// A stream that fires once, when the shell exits.
    pub fn exit_stream(&self) -> watch::Receiver<bool> {
        self.inner.exit_rx.clone()
    }

    /// Whether the shell process is alive.
    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::Relaxed)
    }

    /// Whether the terminal has been marked closed, which `close` sets
    /// before the read thread notices the shell's death.
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Relaxed)
    }

    /// Whether this terminal started with its in-session sudo-clear helper.
    /// A spawn-time fact: a shell that exited keeps reporting it.
    pub fn has_sudo_clear_helper(&self) -> bool {
        self.helper_started
    }

    /// Why the terminal started without the sudo-clear helper, when it did.
    pub fn sudo_clear_helper_error(&self) -> Option<&str> {
        self.helper_error.as_deref()
    }

    /// The shell's own exit, once it has one.
    pub fn shell_exit(&self) -> Option<Exit> {
        *self.inner.shell_exit.lock()
    }

    pub fn cols(&self) -> u16 {
        self.inner.cols.load(Ordering::Relaxed)
    }

    pub fn rows(&self) -> u16 {
        self.inner.rows.load(Ordering::Relaxed)
    }

    pub fn shell(&self) -> &str {
        &self.inner.shell
    }

    pub fn cwd(&self) -> &Path {
        &self.inner.cwd
    }

    /// Ask the terminal's in-session helper to run `program -k`, clearing the
    /// sudo timestamp cached for this terminal's tty and session.
    ///
    /// **The helper lives in the shell's own session.** macOS sudo keys its
    /// tty timestamp on the device, the calling session id and the session
    /// leader's start time, so a `sudo -k` run from the server's session
    /// cannot clear the seat's record. `program` is the absolute `sudo` path
    /// the caller resolved from the seat's PATH; the helper runs it with the
    /// seat's controlling terminal as stdin and the seat's environment, in
    /// the shell's session. Nothing is typed into the shell. The wait is
    /// bounded by a 2 s timeout. A host whose sudoers sets
    /// `timestamp_type=ppid` keys the cache on a parent process and is not
    /// cleared here.
    pub fn request_sudo_clear(&self, program: &Path) -> Result<(), SudoClearError> {
        if !program.is_absolute() {
            return Err(SudoClearError::InvalidProgram(format!(
                "{} is not an absolute path",
                program.display()
            )));
        }
        let Some(program_text) = program.to_str() else {
            return Err(SudoClearError::InvalidProgram(format!(
                "{} is not valid UTF-8",
                program.display()
            )));
        };
        if program_text.is_empty() || program_text.chars().any(char::is_control) {
            return Err(SudoClearError::InvalidProgram(format!(
                "{} cannot be sent to the clear helper",
                program.display()
            )));
        }
        if self.is_closed() {
            return Err(SudoClearError::Closed);
        }
        if !self.is_alive() {
            return Err(SudoClearError::ShellExited);
        }
        let channel = self.inner.sudo_clear.lock().as_ref().map(Arc::clone);
        let Some(channel) = channel else {
            return Err(if self.helper_started {
                SudoClearError::ShellExited
            } else {
                SudoClearError::NoHelper
            });
        };
        let mut clear = channel.lock();
        // **A close or shell exit that landed while an earlier request held
        // the lock fails fast** rather than writing into a dead channel.
        if self.is_closed() {
            return Err(SudoClearError::Closed);
        }
        if !self.is_alive() {
            return Err(SudoClearError::ShellExited);
        }
        clear.request(program_text)
    }

    /// The title the shell last set, when it set one.
    pub fn title(&self) -> String {
        self.inner.title.lock().clone()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.inner.close();
        if let Some(thread) = self.thread.lock().take() {
            let _ = thread.join();
        }
        if let Some(shim) = &self.inner.shim {
            let _ = std::fs::remove_dir_all(shim);
        }
    }
}

/// The listener `Term` reports its own responses through.
#[derive(Clone)]
struct Listener {
    events: Arc<Mutex<Vec<Event>>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        self.events.lock().push(event);
    }
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// The terminal's handle on its sudo-clear helper. Shared so a shell exit can
/// drop the terminal's reference without waiting on an in-flight request; the
/// last reference closes the FIFOs and removes the directory.
type SudoClearChannel = Arc<Mutex<SudoClear>>;

/// The FIFOs and answer state behind one terminal's sudo-clear helper.
struct SudoClear {
    dir: PathBuf,
    req_path: PathBuf,
    ack_path: PathBuf,
    req: std::fs::File,
    ack: std::fs::File,
    /// Whether the helper's startup ready line has been read; once seen it
    /// holds for the channel's lifetime.
    ready: bool,
    next_nonce: u64,
    /// Answer bytes that do not yet end a line.
    pending: Vec<u8>,
    /// The response block in progress: nonce line, status line, stderr
    /// lines, until `SUDO_CLEAR_END`.
    block: Vec<String>,
    block_bytes: usize,
    block_truncated: bool,
    /// Whether the parser is dropping the tail of an over-long line.
    discarding_line: bool,
}

impl Drop for SudoClear {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl SudoClear {
    /// Create the private temp dir and its two FIFOs, then open the request
    /// end read-write (so it never blocks and stays the writer's anchor) and
    /// the answer end read-only non-blocking.
    fn open() -> Result<Self, String> {
        let nanos =
            SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_nanos());
        let seq = NEXT_SUDO_CLEAR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join(format!("forge-terminal-sudo-{}-{nanos}-{seq}", std::process::id()));
        if dir.to_str().is_none() {
            return Err(format!(
                "the clear FIFO directory path is not valid UTF-8: {}",
                dir.display()
            ));
        }
        let mut builder = std::fs::DirBuilder::new();
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder.create(&dir).map_err(|error| {
            format!("the clear FIFO directory {} could not be made: {error}", dir.display())
        })?;
        let req_path = dir.join("req");
        let ack_path = dir.join("ack");
        let opened = (|| -> Result<(std::fs::File, std::fs::File), String> {
            let mkfifo =
                if Path::new("/usr/bin/mkfifo").exists() { "/usr/bin/mkfifo" } else { "mkfifo" };
            run_mkfifo(mkfifo, &req_path, &ack_path)?;
            let req = rustix::fs::open(
                &req_path,
                rustix::fs::OFlags::RDWR
                    | rustix::fs::OFlags::NONBLOCK
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map_err(|error| {
                format!(
                    "the clear request FIFO {} could not be opened: {error}",
                    req_path.display()
                )
            })?;
            let ack = rustix::fs::open(
                &ack_path,
                rustix::fs::OFlags::RDONLY
                    | rustix::fs::OFlags::NONBLOCK
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map_err(|error| {
                format!("the clear answer FIFO {} could not be opened: {error}", ack_path.display())
            })?;
            Ok((std::fs::File::from(req), std::fs::File::from(ack)))
        })();
        match opened {
            Ok((req, ack)) => Ok(Self {
                dir,
                req_path,
                ack_path,
                req,
                ack,
                ready: false,
                next_nonce: 0,
                pending: Vec::new(),
                block: Vec::new(),
                block_bytes: 0,
                block_truncated: false,
                discarding_line: false,
            }),
            Err(error) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(error)
            }
        }
    }

    fn req_path(&self) -> &Path {
        &self.req_path
    }

    fn ack_path(&self) -> &Path {
        &self.ack_path
    }

    /// Drop any partial response state so a timed-out or failed request
    /// cannot poison the parser for the next one.
    fn reset_parser(&mut self) {
        self.pending.clear();
        self.block.clear();
        self.block_bytes = 0;
        self.block_truncated = false;
        self.discarding_line = false;
    }

    /// Consume complete lines from `pending` until the helper's ready line is
    /// found, or return false when more bytes are needed.
    fn consume_ready_line(&mut self) -> bool {
        while let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
            let raw: Vec<u8> = self.pending.drain(..=position).collect();
            let mut line = &raw[..raw.len().saturating_sub(1)];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            if String::from_utf8_lossy(line) == shell::SUDO_CLEAR_READY {
                return true;
            }
        }
        false
    }

    /// Wait for the helper's startup ready line within `deadline`. **A FIFO
    /// with no writer yet cannot be told from a closed helper**, so an EOF or
    /// a hangup before the ready line is retried in poll slices; once the
    /// line arrives it is remembered for the channel's lifetime and a later
    /// EOF is the closed helper.
    fn wait_ready(&mut self, program: &str, deadline: Instant) -> Result<(), SudoClearError> {
        if self.ready {
            return Ok(());
        }
        loop {
            if self.consume_ready_line() {
                self.ready = true;
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(request_timeout(program));
            }
            let timespec = timespec_for(remaining.min(SUDO_CLEAR_POLL_SLICE));
            let mut fds = [PollFd::new(&self.ack, PollFlags::IN)];
            match poll(&mut fds, Some(&timespec)) {
                Ok(0) => {}
                Ok(_) => {
                    let flags = fds[0].revents();
                    if flags.intersects(PollFlags::ERR | PollFlags::NVAL) {
                        return Err(SudoClearError::Read(format!(
                            "the clear answer FIFO reported {flags:?}"
                        )));
                    }
                    if flags.intersects(PollFlags::HUP) && !flags.contains(PollFlags::IN) {
                        // **A FIFO with no writer yet reports HUP on Linux**:
                        // wait out a short slice instead of spinning until the
                        // helper opens its answer end.
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            return Err(request_timeout(program));
                        }
                        std::thread::sleep(
                            remaining.min(SUDO_CLEAR_POLL_SLICE).min(Duration::from_millis(10)),
                        );
                    }
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(SudoClearError::Read(error.to_string())),
            }
            let mut buffer = [0u8; 4096];
            loop {
                if Instant::now() >= deadline {
                    return Err(request_timeout(program));
                }
                match (&self.ack).read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        self.pending.extend_from_slice(&buffer[..n]);
                        if self.consume_ready_line() {
                            self.ready = true;
                            return Ok(());
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(SudoClearError::Read(error.to_string())),
                }
            }
        }
    }

    /// Send one `sudo -k` request and wait up to [`SUDO_CLEAR_TIMEOUT`] for
    /// its matching answer. The helper's ready handshake, the request write
    /// and the answer read share the one deadline, so a dead or hung helper
    /// cannot block the caller past it. Answers to earlier timed-out requests
    /// are discarded when their nonce does not match.
    fn request(&mut self, program: &str) -> Result<(), SudoClearError> {
        let deadline = Instant::now() + SUDO_CLEAR_TIMEOUT;
        // A failed ready wait keeps its pending bytes: the next request
        // resumes reading the ready line rather than losing a prefix.
        self.wait_ready(program, deadline)?;
        self.reset_parser();
        let result = self.request_bounded(program, deadline);
        if result.is_err() {
            self.reset_parser();
        }
        result
    }

    fn request_bounded(&mut self, program: &str, deadline: Instant) -> Result<(), SudoClearError> {
        self.next_nonce = self.next_nonce.wrapping_add(1);
        if self.next_nonce == 0 {
            self.next_nonce = 1;
        }
        let nonce = format!("{}-{:x}", std::process::id(), self.next_nonce);
        let line = format!("{nonce} {program}\n");
        self.write_request(line.as_bytes(), program, deadline)?;
        loop {
            if let Some(result) = self.drain(&nonce, program) {
                return result;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(request_timeout(program));
            }
            let timespec = timespec_for(remaining.min(SUDO_CLEAR_POLL_SLICE));
            let mut fds = [PollFd::new(&self.ack, PollFlags::IN)];
            match poll(&mut fds, Some(&timespec)) {
                Ok(0) => {}
                Ok(_) => {
                    let flags = fds[0].revents();
                    if flags.intersects(PollFlags::ERR | PollFlags::NVAL) {
                        return Err(SudoClearError::Read(format!(
                            "the clear answer FIFO reported {flags:?}"
                        )));
                    }
                    if flags.intersects(PollFlags::HUP) && !flags.contains(PollFlags::IN) {
                        return Err(SudoClearError::HelperClosed);
                    }
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(SudoClearError::Read(error.to_string())),
            }
            let mut buffer = [0u8; 4096];
            loop {
                if Instant::now() >= deadline {
                    return Err(request_timeout(program));
                }
                match (&self.ack).read(&mut buffer) {
                    Ok(0) => return Err(SudoClearError::HelperClosed),
                    Ok(n) => {
                        self.pending.extend_from_slice(&buffer[..n]);
                        if let Some(result) = self.drain(&nonce, program) {
                            return result;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(SudoClearError::Read(error.to_string())),
                }
            }
        }
    }

    /// Write the whole request line without blocking past `deadline`: the
    /// request FIFO is non-blocking, so a full pipe polls for writability
    /// with the time left.
    fn write_request(
        &mut self,
        line: &[u8],
        program: &str,
        deadline: Instant,
    ) -> Result<(), SudoClearError> {
        let mut sent = 0usize;
        while sent < line.len() {
            match (&self.req).write(&line[sent..]) {
                Ok(0) => {
                    return Err(SudoClearError::Request(
                        "the clear request FIFO accepted no bytes".to_owned(),
                    ));
                }
                Ok(written) => sent += written,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(request_timeout(program));
                    }
                    let timespec = timespec_for(remaining);
                    let mut fds = [PollFd::new(&self.req, PollFlags::OUT)];
                    match poll(&mut fds, Some(&timespec)) {
                        Ok(0) | Err(rustix::io::Errno::INTR) => {}
                        Ok(_) => {
                            let flags = fds[0].revents();
                            if flags.intersects(PollFlags::ERR | PollFlags::NVAL) {
                                return Err(SudoClearError::Request(format!(
                                    "the clear request FIFO reported {flags:?}"
                                )));
                            }
                        }
                        Err(error) => return Err(SudoClearError::Request(error.to_string())),
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(SudoClearError::Request(error.to_string())),
            }
        }
        Ok(())
    }

    /// Consume complete lines from `pending`, assembling response blocks and
    /// returning the answer whose nonce matches this request. **While no block
    /// is open, lines are ignored unless they are the current request's nonce
    /// line**, so a timed-out request's complete answer block arriving ahead
    /// of the fresh one is dropped whole. A sentinel line with a non-empty
    /// suffix terminates the block whose first line equals that suffix. A bare
    /// sentinel carries no suffix and ends no block: it is an ordinary line,
    /// the status line if the status line is still missing and stderr
    /// otherwise. An unterminated line that passes [`SUDO_CLEAR_STDERR_MAX`]
    /// is discarded through its newline so `pending` stays bounded.
    fn drain(&mut self, nonce: &str, program: &str) -> Option<Result<(), SudoClearError>> {
        loop {
            if self.discarding_line {
                if let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
                    self.pending.drain(..=position);
                    self.discarding_line = false;
                    self.note_truncated_line();
                    continue;
                }
                self.pending.clear();
                return None;
            }
            let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') else {
                if self.pending.len() > SUDO_CLEAR_STDERR_MAX {
                    self.pending.clear();
                    self.discarding_line = true;
                    self.note_truncated_line();
                }
                return None;
            };
            let overlong = position > SUDO_CLEAR_STDERR_MAX;
            let raw: Vec<u8> = self.pending.drain(..=position).collect();
            if overlong {
                self.note_truncated_line();
                continue;
            }
            let mut line = &raw[..raw.len().saturating_sub(1)];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            let line = String::from_utf8_lossy(line).into_owned();
            if let Some(suffix) =
                line.strip_prefix(SUDO_CLEAR_END).filter(|suffix| !suffix.is_empty())
            {
                if self.block.first().is_some_and(|first| first == suffix) {
                    let block = std::mem::take(&mut self.block);
                    let truncated = std::mem::take(&mut self.block_truncated);
                    self.block_bytes = 0;
                    if suffix == nonce && block.len() >= 2 {
                        let status = block[1].trim().parse::<i32>().unwrap_or(-1);
                        let mut stderr = block[2..].join("\n");
                        if truncated {
                            if !stderr.is_empty() {
                                stderr.push('\n');
                            }
                            stderr.push_str("(stderr truncated)");
                        }
                        if status == 0 {
                            return Some(Ok(()));
                        }
                        return Some(Err(SudoClearError::Failed {
                            program: PathBuf::from(program),
                            status,
                            stderr,
                        }));
                    }
                }
                continue;
            }
            if self.block.is_empty() {
                if line != nonce {
                    continue;
                }
                self.block.push(line);
                self.block_bytes = 0;
                self.block_truncated = false;
                continue;
            }
            if self.block.len() < 2 {
                self.block.push(line);
            } else if self.block_bytes + line.len() <= SUDO_CLEAR_STDERR_MAX {
                self.block_bytes += line.len();
                self.block.push(line);
            } else {
                self.block_truncated = true;
            }
        }
    }

    /// Record that a line was dropped for length. A nonce or status line
    /// that long cannot belong to any request, so the partial block is
    /// cleared and the sentinel will discard whatever follows.
    fn note_truncated_line(&mut self) {
        if self.block.len() < 2 {
            self.block.clear();
            self.block_bytes = 0;
        }
        self.block_truncated = true;
    }
}

/// Create the clear channel's two FIFOs with a bounded wait, so a stuck
/// `mkfifo` cannot hang the terminal's spawn.
fn run_mkfifo(mkfifo: &str, req: &Path, ack: &Path) -> Result<(), String> {
    let child = std::process::Command::new(mkfifo)
        .arg(req)
        .arg(ack)
        .spawn()
        .map_err(|error| format!("{mkfifo} could not start for {}: {error}", req.display()))?;
    let label = format!("{mkfifo} for {}", req.display());
    let status = wait_child_bounded(child, &label, MKFIFO_TIMEOUT)?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{mkfifo} exited with {status} for {}", req.display()))
    }
}

/// Wait for `child` at most `timeout`, killing and reaping it on expiry.
fn wait_child_bounded(
    mut child: std::process::Child,
    program: &str,
    timeout: Duration,
) -> Result<std::process::ExitStatus, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait for {program}: {error}"));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} did not finish within {timeout:?}"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The timeout error for a request whose answer did not arrive in time.
fn request_timeout(program: &str) -> SudoClearError {
    SudoClearError::Timeout { program: program.to_owned(), timeout: SUDO_CLEAR_TIMEOUT }
}

/// Convert a remaining duration for `rustix::event::poll`.
fn timespec_for(duration: Duration) -> Timespec {
    let secs = i64::try_from(duration.as_secs()).unwrap_or(i64::MAX);
    let nsecs = i64::from(duration.subsec_nanos());
    Timespec { tv_sec: secs, tv_nsec: nsecs as _ }
}

struct Inner {
    writer: Mutex<std::fs::File>,
    term: FairMutex<Term<Listener>>,
    events: Arc<Mutex<Vec<Event>>>,
    osc: Mutex<Osc133>,
    output: broadcast::Sender<OutputChunk>,
    state_tx: watch::Sender<State>,
    state_rx: watch::Receiver<State>,
    exit_tx: watch::Sender<bool>,
    exit_rx: watch::Receiver<bool>,
    seq: AtomicU32,
    /// The lifetime count of lines that entered the buffer, read cursors
    /// measured in it. Written under the term lock, so it is consistent with
    /// the grid a read sees.
    lines: AtomicU64,
    history: usize,
    child_pid: i32,
    closed: AtomicBool,
    /// Whether the read loop has reaped the shell child. Guarded with
    /// `close`'s process-group kill so a reaped pid (which the OS may have
    /// recycled) is never signalled.
    reaped: Mutex<bool>,
    /// Test-only count of process-group kill attempts, so the reaped-close
    /// path can prove it made none.
    #[cfg(test)]
    kill_attempts: std::sync::atomic::AtomicUsize,
    alive: AtomicBool,
    cols: AtomicU16,
    rows: AtomicU16,
    shell: String,
    cwd: PathBuf,
    sudo_clear: Mutex<Option<SudoClearChannel>>,
    shim: Option<PathBuf>,
    last_output: Mutex<Instant>,
    shell_exit: Mutex<Option<Exit>>,
    title: Mutex<String>,
    resize_tx: std::sync::mpsc::Sender<(u16, u16)>,
}

impl Inner {
    /// Drop the sudo-clear channel as the shell ends: the terminal's reference
    /// is released under the short map lock without waiting on an in-flight
    /// request; when the last reference goes, the FIFO fds close, the temp
    /// directory is removed, and the helper reads EOF on its request FIFO and
    /// exits.
    fn release_sudo_clear(&self) {
        let mut slot = self.sudo_clear.lock();
        let taken = slot.take();
        drop(taken);
    }

    fn write(&self, bytes: &[u8]) -> Result<(), Error> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(Error::Closed);
        }
        let mut writer = self.writer.lock();
        // A partial write has already put its prefix on the wire, so the
        // retry resumes at the offset rather than repeating it.
        let mut sent = 0usize;
        for _ in 0..WRITE_RETRIES {
            match writer.write(&bytes[sent..]) {
                Ok(written) => {
                    sent += written;
                    if sent == bytes.len() {
                        *self.last_output.lock() = Instant::now();
                        return Ok(());
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(Error::Write(error.to_string())),
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(Error::Write("the PTY did not accept the input".to_owned()))
    }

    fn close(&self) {
        // **Held across the closed check, the kill and a reap look**: a reap
        // landing on the read loop's thread either finished before this look
        // or waits until the kill returns, and the read loop's exit guard
        // marks the child reaped under the same lock, so no close can signal
        // a reaped pid.
        let reaped = self.reaped.lock();
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if *reaped {
            return;
        }
        self.signal_process_group();
    }

    fn signal_process_group(&self) {
        if let Some(pid) = Pid::from_raw(self.child_pid) {
            #[cfg(test)]
            self.kill_attempts.fetch_add(1, Ordering::SeqCst);
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }

    /// End the terminal as the read loop leaves it: a still-live child is
    /// closed and its process group killed. A shell whose
    /// `ChildEvent::Exited` was observed before a hangup stays unclosed and
    /// still reports `ShellExited`; the hangup path closes the terminal
    /// first, so `request_sudo_clear` reports `Closed` there. The child is
    /// marked reaped because the Pty drops right after the loop and reaps it,
    /// so a later close can never signal a recycled pid.
    fn finish_read_loop(&self) {
        let mut reaped = self.reaped.lock();
        if !*reaped && !self.closed.load(Ordering::SeqCst) {
            self.closed.store(true, Ordering::SeqCst);
            self.signal_process_group();
        }
        *reaped = true;
    }

    /// Take the PTY's next child event while holding the reap lock; an exit
    /// marks the child reaped before any concurrent `close` can look.
    fn next_child_event(&self, pty: &mut tty::Pty) -> Option<ChildEvent> {
        let mut reaped = self.reaped.lock();
        let event = pty.next_child_event();
        if matches!(event, Some(ChildEvent::Exited(_))) {
            *reaped = true;
        }
        event
    }

    fn publish_state(&self) {
        let state = self.state();
        // **Only a real transition notifies.** Every read batch republishes,
        // and a watcher that announced each one would push a frame per chunk.
        let _ = self.state_tx.send_if_modified(|current| {
            if *current == state {
                return false;
            }
            *current = state;
            true
        });
    }

    /// **A dead shell is not running anything.** Its marks still hold the last
    /// command, so the classifier alone would report a running session whose
    /// last exit is stale; the shell's own exit is the honest answer.
    fn state(&self) -> State {
        if !self.alive.load(Ordering::Relaxed) {
            let exit =
                self.shell_exit.lock().map(|exit| Exit { code: exit.code, signal: exit.signal });
            return State { running: false, exit, source: state::Source::Exact };
        }
        let marks = self.osc.lock().marks();
        let quiet = self.last_output.lock().elapsed() > QUIET;
        let last_line = {
            let term = self.term.lock();
            last_nonempty_line(&term)
        };
        state::classify(ClassifyInput { marks, quiet, last_line: &last_line })
    }
}

/// The read loop: poll, read, tap, parse, respond, and notice the child.
fn read_loop(inner: Arc<Inner>, pty: tty::Pty, resize_rx: std::sync::mpsc::Receiver<(u16, u16)>) {
    read_loop_with_poll(inner, pty, resize_rx, poll);
}

/// The read loop body with its poll call named, so a test can substitute a
/// failing poll and exercise the production exit path.
fn read_loop_with_poll<F>(
    inner: Arc<Inner>,
    mut pty: tty::Pty,
    resize_rx: std::sync::mpsc::Receiver<(u16, u16)>,
    mut poll_fn: F,
) where
    F: FnMut(&mut [PollFd<'_>], Option<&Timespec>) -> rustix::io::Result<usize>,
{
    let exit = ReadLoopExit { inner: &inner };
    let mut parser: Processor = Processor::new();
    let mut buf = vec![0u8; 65536];
    let timeout = Timespec { tv_sec: 0, tv_nsec: 100_000_000 };
    loop {
        if inner.closed.load(Ordering::Relaxed) {
            break;
        }
        while let Ok((cols, rows)) = resize_rx.try_recv() {
            let window =
                WindowSize { num_lines: rows, num_cols: cols, cell_width: 0, cell_height: 0 };
            pty.on_resize(window);
        }

        let mut fds = [PollFd::new(pty.file(), PollFlags::IN)];
        let mut ended = false;
        match poll_fn(&mut fds, Some(&timeout)) {
            Ok(0) => {}
            Ok(_) => {
                let flags = fds[0].revents();
                if flags.contains(PollFlags::IN) {
                    read_ready(&inner, &mut pty, &mut parser, &mut buf);
                }
                ended = poll_ended(flags);
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => {
                poll_error_ends_terminal(&inner, error);
                break;
            }
        }

        // **The child's own exit is read before a hangup ends the loop**, or
        // the shell's code would be lost to the same poll that reports it.
        if let Some(ChildEvent::Exited(status)) = inner.next_child_event(&mut pty) {
            let exit =
                status.map(|status| Exit { code: status.code(), signal: exit_signal(status) });
            *inner.shell_exit.lock() = exit;
            tracing::debug!(
                event_name = "terminal_exited",
                pid = inner.child_pid,
                exit = ?exit,
                "a terminal's shell exited"
            );
            break;
        }
        if ended {
            // **Nothing is left to read.** The slave side is gone, so polling
            // would spin on the hung-up fd; end the terminal and kill what
            // still ran on it.
            inner.close();
            // **The hangup is how a shell's exit first shows on Linux.** The
            // SIGCHLD can land a moment after the hangup, so the reap is
            // waited for and the shell's own code is kept; a child the kill
            // ended reports its signal instead.
            let deadline = Instant::now() + Duration::from_millis(200);
            loop {
                if let Some(ChildEvent::Exited(status)) = inner.next_child_event(&mut pty) {
                    let exit = status
                        .map(|status| Exit { code: status.code(), signal: exit_signal(status) });
                    *inner.shell_exit.lock() = exit;
                    tracing::debug!(
                        event_name = "terminal_exited",
                        pid = inner.child_pid,
                        exit = ?exit,
                        "a terminal's shell exited"
                    );
                    break;
                }
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            break;
        }
    }
    drop(exit);
    drop(inner);
    drop(resize_rx);
}

/// Ends the read loop's terminal bookkeeping however the loop leaves,
/// including an unwind: clears `alive`, publishes the final state, fires the
/// exit stream, releases the sudo-clear channel, then marks the child reaped.
/// It closes the terminal when the child has not been marked reaped and the
/// terminal is unclosed: a shell whose `ChildEvent::Exited` was observed
/// before any hangup stays unclosed and still reports `ShellExited`, while
/// the hangup path closes the terminal first and reports `Closed`. The child
/// is marked reaped under the same lock as `close`, before the Pty's own
/// drop reaps it.
struct ReadLoopExit<'a> {
    inner: &'a Inner,
}

impl Drop for ReadLoopExit<'_> {
    fn drop(&mut self) {
        // **The exit is published before the channel is released**: an exit
        // watcher must not wait on an in-flight clear's channel lock, and the
        // request's own error is read against the dead-shell state. Running
        // this here gives a normal exit and an unwind identical teardown.
        self.inner.alive.store(false, Ordering::Relaxed);
        self.inner.publish_state();
        let _ = self.inner.exit_tx.send(true);
        self.inner.release_sudo_clear();
        self.inner.finish_read_loop();
    }
}

/// A poll error ends the terminal: close it here so `closed` is set before
/// the post-loop exit bookkeeping (`alive`, the published state and the exit
/// channel). `ReadLoopExit` independently closes any still-live unclosed
/// child on every exit, unwind included.
fn poll_error_ends_terminal(inner: &Inner, error: rustix::io::Errno) {
    tracing::debug!(
        event_name = "terminal_poll_failed",
        pid = inner.child_pid,
        %error,
        "the terminal's poll failed; the terminal ends"
    );
    inner.close();
}

/// Read everything the PTY has, tap it, parse it, and answer the terminal's
/// own queries.
fn read_ready(inner: &Arc<Inner>, pty: &mut tty::Pty, parser: &mut Processor, buf: &mut [u8]) {
    loop {
        match pty.reader().read(buf) {
            Ok(0) => break,
            Ok(n) => {
                let bytes = &buf[..n];
                inner.osc.lock().feed(bytes);
                // **Parse and sequence under one lock.** A reader that sees
                // sequence N can repaint and know every chunk below N is in
                // the screen; a sequence bumped before the parse would let a
                // chunk be skipped as "already drawn" while it was not.
                let seq = {
                    let mut term = inner.term.lock();
                    let mut appended = inner.lines.load(Ordering::Relaxed);
                    parser::advance(parser, &mut term, bytes, inner.history, &mut appended);
                    inner.lines.store(appended, Ordering::Relaxed);
                    inner.seq.fetch_add(1, Ordering::Relaxed)
                };
                let _ = inner.output.send(OutputChunk { seq, bytes: bytes.to_vec() });
                *inner.last_output.lock() = Instant::now();
                drain_responses(inner, pty);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => {
                tracing::debug!(
                    event_name = "terminal_read_failed",
                    pid = inner.child_pid,
                    %error,
                    "the terminal's read failed; the terminal ends"
                );
                break;
            }
        }
    }
    inner.publish_state();
}

/// Write the terminal's own responses (a device-attributes answer, a colour
/// report) back to the PTY, and keep the title the shell set.
fn drain_responses(inner: &Arc<Inner>, pty: &mut tty::Pty) {
    let events: Vec<Event> = {
        let mut events = inner.events.lock();
        std::mem::take(&mut *events)
    };
    for event in events {
        match event {
            Event::PtyWrite(text) => {
                let _ = pty.writer().write_all(text.as_bytes());
            }
            Event::Title(title) => *inner.title.lock() = title,
            Event::ResetTitle => inner.title.lock().clear(),
            _ => {}
        }
    }
}

/// Whether a poll's flags say the terminal is over: the slave side is gone or
/// the fd errored, so no byte can arrive again.
fn poll_ended(flags: PollFlags) -> bool {
    flags.intersects(PollFlags::HUP | PollFlags::ERR)
}

/// The last non-empty line on the visible screen.
fn last_nonempty_line<T: EventListener>(term: &Term<T>) -> String {
    let grid = term.grid();
    for row in (0..grid.screen_lines()).rev() {
        let line = alacritty_terminal::index::Line(i32::try_from(row).unwrap_or(i32::MAX));
        let text: String = (&grid[line]).into_iter().map(|cell| cell.c).collect();
        let trimmed = text.trim_end();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    String::new()
}

/// The signal a process died from, when it did.
fn exit_signal(status: std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(shell: &str) -> TerminalConfig {
        let mut env = HashMap::new();
        env.insert("HOME".to_owned(), std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_owned()));
        env.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
        TerminalConfig {
            shell: shell.to_owned(),
            cwd: std::env::temp_dir(),
            env,
            cols: 80,
            rows: 24,
            scrollback_lines: 2000,
        }
    }

    /// The child pids whose read loop logged `terminal_poll_failed`, written
    /// from the read thread's scoped subscriber.
    static POLL_FAILED_PIDS: std::sync::OnceLock<Mutex<Vec<i32>>> = std::sync::OnceLock::new();

    /// Captures only the `terminal_poll_failed` event's pid, so a test can
    /// prove the production poll-error path ran on the read thread.
    struct PollFailedCapture;

    impl tracing::Subscriber for PollFailedCapture {
        fn register_callsite(
            &self,
            _metadata: &'static tracing::Metadata<'static>,
        ) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::always()
        }

        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            struct Visitor {
                event_name: Option<String>,
                pid: Option<i32>,
            }
            impl tracing::field::Visit for Visitor {
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    if field.name() == "event_name" {
                        self.event_name = Some(value.to_owned());
                    }
                }

                fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
                    if field.name() == "pid" {
                        self.pid = i32::try_from(value).ok();
                    }
                }

                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "event_name" {
                        self.event_name = Some(format!("{value:?}"));
                    }
                }
            }
            let mut visitor = Visitor { event_name: None, pid: None };
            event.record(&mut visitor);
            if visitor.event_name.as_deref() == Some("terminal_poll_failed")
                && let Some(pid) = visitor.pid
            {
                POLL_FAILED_PIDS.get_or_init(|| Mutex::new(Vec::new())).lock().push(pid);
            }
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    fn failing_poll(
        _fds: &mut [PollFd<'_>],
        _timeout: Option<&Timespec>,
    ) -> rustix::io::Result<usize> {
        Err(rustix::io::Errno::INVAL)
    }

    fn run_with_failing_poll(
        inner: Arc<Inner>,
        pty: tty::Pty,
        resize_rx: std::sync::mpsc::Receiver<(u16, u16)>,
    ) {
        tracing::subscriber::with_default(PollFailedCapture, || {
            read_loop_with_poll(inner, pty, resize_rx, failing_poll);
        });
    }

    /// **The whole loop, end to end.** A shell is spawned, a command typed,
    /// its output read off the screen, and the terminal closed cleanly.
    #[test]
    fn a_shell_runs_a_command_and_the_screen_carries_its_output() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        // Wait for the shell to be ready, then type a command.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !terminal.screen().text.trim().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        terminal.write_text("echo FORGE_TERMINAL_MARKER_$((6*7))\r").expect("a write");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found = false;
        while Instant::now() < deadline {
            if terminal.screen().text.contains("FORGE_TERMINAL_MARKER_42") {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(found, "the command's output reached the screen: {:?}", terminal.screen().text);
        terminal.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.is_alive() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!terminal.is_alive(), "the shell ended");
    }

    /// The output stream carries the bytes the screen was built from, with a
    /// monotonic sequence.
    #[test]
    fn the_output_stream_carries_the_bytes_with_a_sequence() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        let mut output = terminal.subscribe();
        terminal.write_text("echo STREAM_MARKER\r").expect("a write");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            match output.try_recv() {
                Ok(chunk) => {
                    seen.push(chunk.seq);
                    if String::from_utf8_lossy(&chunk.bytes).contains("STREAM_MARKER") {
                        break;
                    }
                }
                Err(broadcast::error::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        assert!(!seen.is_empty(), "the stream carried the shell's output");
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "the sequence is monotonic");
        terminal.close();
    }

    /// A resize reaches the PTY and the model, and the model reflows.
    #[test]
    fn a_resize_reaches_the_model() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        terminal.resize(100, 30).expect("a resize");
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && terminal.cols() != 100 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(terminal.cols(), 100);
        assert_eq!(terminal.rows(), 30);
        terminal.close();
    }

    /// Closing kills the terminal's process group, not just the PTY: a child
    /// that never reads the terminal is still gone.
    #[test]
    fn closing_a_terminal_kills_its_process_group() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.screen().text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        terminal.write_text("echo PID=$$\r").expect("a write");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut pid = None;
        while Instant::now() < deadline && pid.is_none() {
            let screen = terminal.screen().text;
            pid = screen
                .split_whitespace()
                .filter_map(|word| word.strip_prefix("PID="))
                .find_map(|pid| pid.parse::<i32>().ok());
            if pid.is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let Some(pid) = pid else {
            panic!("the shell printed its pid: {:?}", terminal.screen().text);
        };
        // `exec` keeps the pid and the process group, so the sleep stands in
        // for the shell without touching the terminal; the ignored HUP
        // outlives exec, so closing the PTY alone does not end it.
        terminal.write_text("trap \"\" HUP; exec sleep 300\r").expect("a write");
        std::thread::sleep(Duration::from_millis(200));
        terminal.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut gone = false;
        while Instant::now() < deadline && !gone {
            if let Some(pid) = Pid::from_raw(pid) {
                gone = rustix::process::test_kill_process(pid).is_err();
            }
            if !gone {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if !gone {
            // The PTY's own drop waits for the child, so a child this close
            // failed to reach would hang the assertion instead of failing it.
            if let Some(pid) = Pid::from_raw(pid) {
                let _ = rustix::process::kill_process(pid, Signal::KILL);
            }
        }
        assert!(gone, "the terminal's process group was killed");
    }

    /// **A cwd the PTY cannot enter is refused by name.** alacritty ignores
    /// the child's chdir failure, which would run the shell in forge's own
    /// launch directory.
    #[test]
    fn a_cwd_that_cannot_be_entered_is_refused() {
        let mut bad = config("/bin/sh");
        bad.cwd = PathBuf::from("/definitely/not/a/forge/terminal/cwd");
        let Err(error) = Terminal::spawn(&bad) else {
            panic!("the cwd is refused");
        };
        assert!(
            error.to_string().contains("/definitely/not/a/forge/terminal/cwd"),
            "the error names the path: {error}"
        );
    }

    /// **A shell that cannot be executed is a spawn error naming the
    /// program**, rather than a wrapped shell that starts and exits 127.
    #[test]
    fn an_unusable_absolute_shell_is_refused_by_name() {
        use std::os::unix::fs::PermissionsExt as _;
        let missing = "/definitely/not/a/forge/shell";
        let Err(error) = Terminal::spawn(&config(missing)) else {
            panic!("a missing shell is refused");
        };
        assert!(matches!(error, Error::Spawn(_)), "{error}");
        assert!(error.to_string().contains(missing), "the error names the shell: {error}");

        let dir = tempfile::tempdir().expect("tempdir");
        let plain = dir.path().join("not-executable");
        std::fs::write(&plain, "#!/bin/sh\n").expect("write");
        let mut perms = std::fs::metadata(&plain).expect("metadata").permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&plain, perms).expect("chmod");
        let plain_text = plain.display().to_string();
        let Err(error) = Terminal::spawn(&config(&plain_text)) else {
            panic!("a non-executable shell is refused");
        };
        assert!(matches!(error, Error::Spawn(_)), "{error}");
        assert!(error.to_string().contains(&plain_text), "the error names the shell: {error}");
    }

    /// **The wrapper execs the real shell in place**: the shell's own `$$`
    /// is the terminal's child pid and its `$0` is the configured shell, so
    /// the seat shell keeps the pid, argv and session it would have had
    /// unwrapped.
    #[test]
    fn the_wrapped_shell_runs_with_the_terminal_child_pid_and_argv() {
        let terminal = Terminal::spawn(&config("/bin/bash")).expect("a terminal");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.screen().text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        terminal.write_text("echo PID=$$ ARGV=$0\r").expect("write the pid probe");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut text = String::new();
        while Instant::now() < deadline {
            text = terminal.screen().text;
            if text.contains("PID=") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid = text
            .split_whitespace()
            .filter_map(|word| word.strip_prefix("PID="))
            .find_map(|pid| pid.parse::<i32>().ok())
            .unwrap_or_else(|| panic!("the shell printed its pid: {text:?}"));
        assert_eq!(pid, terminal.inner.child_pid, "the shell runs as the terminal's child pid");
        assert!(text.contains("ARGV=/bin/bash"), "the shell kept its configured argv: {text:?}");
        terminal.close();
    }

    /// **A dead shell is not running and reports its own exit**, not the last
    /// command's marks.
    #[test]
    fn a_dead_shell_reports_its_own_exit() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.screen().text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        terminal.write_text("exit 3\r").expect("a write");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.is_alive() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let state = terminal.state();
        assert!(!state.running, "the shell is gone: {state:?}");
        assert_eq!(state.exit, Some(Exit { code: Some(3), signal: None }), "{state:?}");
    }

    /// **A close after the shell exited naturally never signals the reaped
    /// child's process group**: that pid can be recycled, so the read loop's
    /// reap is recorded before close looks. The control shows the counter
    /// observes a live terminal's kill.
    #[test]
    fn a_close_after_a_natural_shell_exit_skips_the_process_group_kill() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.screen().text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        terminal.write_text("exit\r").expect("exit the shell");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.is_alive() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!terminal.is_alive(), "the shell exited");
        assert!(*terminal.inner.reaped.lock(), "the read loop reaped the shell child");
        // Whatever the exit path did before the reap, no kill may follow it.
        terminal.inner.kill_attempts.store(0, Ordering::SeqCst);
        terminal.close();
        assert_eq!(
            terminal.inner.kill_attempts.load(Ordering::SeqCst),
            0,
            "close did not signal a reaped process group"
        );

        let live = Terminal::spawn(&config("/bin/sh")).expect("a live terminal");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && live.screen().text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        live.close();
        assert_eq!(
            live.inner.kill_attempts.load(Ordering::SeqCst),
            1,
            "close killed the live group"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && live.is_alive() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// **A hung-up or errored PTY is over.** Polling one again would return
    /// the same flag forever, which was a full-CPU spin reporting the shell
    /// alive.
    #[test]
    fn a_hung_up_or_errored_pty_ends_the_loop() {
        assert!(poll_ended(PollFlags::HUP), "a hangup has nothing left to read");
        assert!(poll_ended(PollFlags::ERR), "an error is not a retry");
        assert!(!poll_ended(PollFlags::IN), "a readable terminal is not over");
    }

    /// **A poll failure closes the terminal before the loop ends and the
    /// loop's exit guard marks the child reaped**, even on an unwind, so no
    /// later close can signal a pid the OS may recycle.
    #[test]
    fn a_poll_error_closes_the_terminal_and_the_exit_guard_marks_it_reaped() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        let inner = Arc::clone(&terminal.inner);
        let result = catch_unwind(AssertUnwindSafe(move || {
            let _exit = ReadLoopExit { inner: &inner };
            poll_error_ends_terminal(&inner, rustix::io::Errno::INVAL);
            panic!("simulated read loop unwind");
        }));
        assert!(result.is_err(), "the simulated unwind propagated");
        assert!(terminal.is_closed(), "the poll failure closed the terminal");
        assert!(*terminal.inner.reaped.lock(), "the exit guard marked the child reaped");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.is_alive() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!terminal.is_alive(), "the shell ended after the poll failure");
    }

    /// **An unwind through the exit guard runs the same teardown as a normal
    /// exit**: a live terminal whose read loop unwinds without `close` being
    /// called is closed and killed, its child marked reaped, its exit
    /// bookkeeping published, and its shell ended.
    #[test]
    fn an_unwind_through_the_exit_guard_closes_a_live_terminal_and_fires_its_exit() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        let exit = terminal.exit_stream();
        let pid = Pid::from_raw(terminal.inner.child_pid).expect("the shell pid");
        let inner = Arc::clone(&terminal.inner);
        let result = catch_unwind(AssertUnwindSafe(move || {
            let _exit = ReadLoopExit { inner: &inner };
            panic!("simulated read loop unwind");
        }));
        assert!(result.is_err(), "the simulated unwind propagated");
        assert!(terminal.is_closed(), "the exit guard closed the live terminal");
        assert!(*terminal.inner.reaped.lock(), "the exit guard marked the child reaped");
        assert!(
            terminal.inner.kill_attempts.load(Ordering::SeqCst) >= 1,
            "the exit guard killed the live process group"
        );
        assert!(!terminal.is_alive(), "the exit guard cleared `alive`");
        assert!(*exit.borrow(), "the exit stream fired on the unwind");
        let deadline = Instant::now() + Duration::from_secs(5);
        while rustix::process::test_kill_process(pid).is_ok() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(
            rustix::process::test_kill_process(pid).is_err(),
            "the shell died after the unwind closed the terminal"
        );
    }

    /// **A poll error in the real read loop body closes the terminal, ends
    /// the loop and logs `terminal_poll_failed`**: a poll substituted with
    /// `Err(INVAL)` drives the production branch through the spawn's own
    /// read thread.
    #[test]
    fn a_failing_poll_in_the_read_loop_closes_the_terminal_and_fires_the_exit() {
        let terminal = Terminal::spawn_with(&config("/bin/sh"), false, run_with_failing_poll)
            .expect("a terminal");
        let exit = terminal.exit_stream();
        let pid = Pid::from_raw(terminal.inner.child_pid).expect("the shell pid");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !*exit.borrow() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(*exit.borrow(), "the exit stream fired for the poll failure");
        assert!(terminal.is_closed(), "the poll failure closed the terminal");
        assert!(!terminal.is_alive(), "the poll failure ended the terminal");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !*terminal.inner.reaped.lock() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(*terminal.inner.reaped.lock(), "the exit guard marked the child reaped");
        assert!(
            terminal.inner.kill_attempts.load(Ordering::SeqCst) >= 1,
            "the poll failure killed the live process group"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while rustix::process::test_kill_process(pid).is_ok() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(
            rustix::process::test_kill_process(pid).is_err(),
            "the shell ended after the poll failure"
        );
        let captured = POLL_FAILED_PIDS.get_or_init(|| Mutex::new(Vec::new())).lock().clone();
        assert!(
            captured.contains(&terminal.inner.child_pid),
            "the production terminal_poll_failed path ran: {captured:?}"
        );
    }

    /// A closed terminal refuses input rather than writing into a dead PTY.
    #[test]
    fn a_closed_terminal_refuses_input() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        terminal.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.is_alive() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(terminal.write_text("x"), Err(Error::Closed)));
    }

    /// A terminal whose FIFO setup succeeded reports its sudo-clear helper
    /// present and carries no unavailable reason.
    #[test]
    fn a_terminal_starts_with_a_sudo_clear_helper() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        assert!(terminal.has_sudo_clear_helper());
        assert_eq!(terminal.sudo_clear_helper_error(), None);
        terminal.close();
    }

    /// **A closed terminal refuses a clear at once.** `close` sets the closed
    /// flag before the read thread notices the shell's death, so a clear
    /// that races a close fails fast rather than waiting out the 2 s bound.
    #[test]
    fn a_clear_on_a_closed_terminal_fails_fast() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        assert!(!terminal.is_closed());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.screen().text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        terminal.close();
        assert!(terminal.is_closed(), "close marks the terminal closed at once");
        let started = Instant::now();
        let result = terminal.request_sudo_clear(Path::new("/bin/true"));
        let elapsed = started.elapsed();
        assert!(matches!(result, Err(SudoClearError::Closed)), "{result:?}");
        assert!(
            elapsed < Duration::from_millis(500),
            "the closed terminal clears fast: {elapsed:?}"
        );
    }

    /// **A shell exit releases the sudo-clear helper and its FIFO
    /// directory**, so a dead terminal leaks no helper, fd or temp dir.
    #[test]
    fn a_shell_exit_releases_the_sudo_clear_channel() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        let dir = {
            let guard = terminal.inner.sudo_clear.lock();
            let clear = guard.as_ref().expect("a sudo-clear helper").lock();
            clear.dir.clone()
        };
        assert!(dir.exists(), "the clear FIFO directory exists while the shell runs");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.screen().text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        terminal.write_text("exit\r").expect("exit the shell");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.is_alive() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!terminal.is_alive(), "the shell exited");
        // The exit is published before the channel is released, so the
        // release is observed without assuming it already ran.
        while Instant::now() < deadline && terminal.inner.sudo_clear.lock().is_some() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            terminal.inner.sudo_clear.lock().is_none(),
            "the clear channel was released on shell exit"
        );
        assert!(!dir.exists(), "the clear FIFO directory was removed: {}", dir.display());
    }

    /// **A terminal without the helper runs its shell unwrapped**: the
    /// immutable spawn-time facts say so, the shell still runs commands, and
    /// a clear request answers NoHelper rather than a misattributed cause.
    #[test]
    fn a_terminal_without_the_helper_starts_unwrapped_and_still_runs_shell_commands() {
        let terminal = Terminal::spawn_inner(&config("/bin/bash"), false).expect("a terminal");
        assert!(!terminal.has_sudo_clear_helper(), "the helper is not reported");
        assert_eq!(
            terminal.sudo_clear_helper_error(),
            Some("the sudo-clear helper was disabled for this terminal")
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.screen().text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        terminal.write_text("echo UNWRAPPED_MARKER_$((6*7))\r").expect("a write");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found = false;
        while Instant::now() < deadline {
            if terminal.screen().text.contains("UNWRAPPED_MARKER_42") {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(found, "the unwrapped shell runs commands: {:?}", terminal.screen().text);
        let error =
            terminal.request_sudo_clear(Path::new("/bin/true")).expect_err("no helper to answer");
        assert!(matches!(error, SudoClearError::NoHelper), "{error:?}");
        terminal.close();
    }

    /// **A shell that exited reports its ended state**: the hangup path closes
    /// the terminal first and reports `Closed`, while a prior observed child
    /// exit stays unclosed and reports `ShellExited`. Either fails fast
    /// without writing to the shell, and the immutable helper facts still
    /// read as at spawn.
    #[test]
    fn a_clear_on_an_exited_shell_reports_its_ended_state() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.screen().text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        terminal.write_text("exit\r").expect("exit the shell");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && terminal.is_alive() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!terminal.is_alive(), "the shell exited");
        let closed = terminal.is_closed();
        assert!(terminal.has_sudo_clear_helper(), "the spawn-time helper fact is immutable");
        assert_eq!(terminal.sudo_clear_helper_error(), None);
        let started = Instant::now();
        let result = terminal.request_sudo_clear(Path::new("/bin/true"));
        let elapsed = started.elapsed();
        if closed {
            assert!(matches!(result, Err(SudoClearError::Closed)), "{result:?}");
        } else {
            assert!(matches!(result, Err(SudoClearError::ShellExited)), "{result:?}");
        }
        assert!(elapsed < Duration::from_millis(500), "the exited shell clears fast: {elapsed:?}");
    }

    /// **A clear program must be an absolute path without control
    /// characters**: the helper reads one newline-terminated program path per
    /// request, so a relative path would resolve against the shell's cwd and a
    /// newline or carriage return could split the request line.
    #[test]
    fn request_sudo_clear_refuses_relative_and_control_character_programs() {
        let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
        let invalid: [&Path; 6] = [
            Path::new("sudo"),
            Path::new("./sudo"),
            Path::new("/usr/bin/su\ndo"),
            Path::new("/usr/bin/su\rdo"),
            Path::new("/usr/bin/su\0do"),
            Path::new("/usr/bin/su\tdo"),
        ];
        for program in invalid {
            let error = terminal
                .request_sudo_clear(program)
                .expect_err("a relative or control-character program is refused");
            assert!(
                matches!(error, SudoClearError::InvalidProgram(_)),
                "{program:?} was refused as {error:?}"
            );
        }
        terminal.close();
    }

    /// Write the helper's startup ready line into a clear channel's answer
    /// FIFO, as the in-session helper does right after opening it.
    fn announce_ready(ack_path: &Path) {
        let mut ack = std::fs::OpenOptions::new()
            .write(true)
            .open(ack_path)
            .expect("open the answer FIFO for the ready line");
        ack.write_all(format!("{}\n", shell::SUDO_CLEAR_READY).as_bytes())
            .expect("write the ready line");
        ack.flush().expect("flush the ready line");
    }

    /// **A starved request FIFO is bounded by the timeout**: a dead or hung
    /// helper that never drains the request pipe must not block the request
    /// write forever.
    #[test]
    fn a_full_request_fifo_times_out_instead_of_blocking() {
        let mut channel = SudoClear::open().expect("a clear channel");
        let chunk = [b'x'; 4096];
        loop {
            match (&channel.req).write(&chunk) {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("filling the request FIFO failed: {error}"),
            }
        }
        announce_ready(&channel.ack_path);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let started = Instant::now();
            let result = channel.request("/bin/true");
            let _ = tx.send((result, started.elapsed()));
        });
        let (result, elapsed) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the request returns bounded instead of blocking on the full FIFO");
        assert!(matches!(result, Err(SudoClearError::Timeout { .. })), "{result:?}");
        assert!(
            elapsed < Duration::from_secs(5),
            "the write was bounded by the timeout: {elapsed:?}"
        );
    }

    /// **A helper that closed its answer pipe is reported as gone** instead
    /// of being polled until the 2 s timeout, once it has announced ready.
    #[test]
    fn a_closed_helper_is_reported_without_waiting_for_the_timeout() {
        let mut channel = SudoClear::open().expect("a clear channel");
        announce_ready(&channel.ack_path);
        let started = Instant::now();
        let result = channel.request("/bin/true");
        let elapsed = started.elapsed();
        assert!(matches!(result, Err(SudoClearError::HelperClosed)), "{result:?}");
        assert!(
            elapsed < Duration::from_secs(1),
            "EOF was read without waiting out the 2 s bound: {elapsed:?}"
        );
    }

    /// **A clear requested immediately after spawn waits for the helper's
    /// ready line** inside the same bound, instead of mistaking the
    /// not-yet-open answer FIFO for a closed helper.
    #[test]
    fn a_clear_immediately_after_spawn_waits_for_the_helper_ready_line() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let program = dir.path().join("clear-ok");
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").expect("write the program");
        let mut perms = std::fs::metadata(&program).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&program, perms).expect("chmod");
        for attempt in 0..5 {
            let terminal = Terminal::spawn(&config("/bin/sh")).expect("a terminal");
            let result = terminal.request_sudo_clear(&program);
            assert!(
                result.is_ok(),
                "a clear right after spawn waits for ready (attempt {attempt}): {result:?}"
            );
            terminal.close();
        }
    }

    /// **A timed-out request resets the parser**, so a stale partial block
    /// cannot poison the next request.
    #[test]
    fn a_timed_out_request_resets_the_parser_and_the_next_request_succeeds() {
        let mut channel = SudoClear::open().expect("a clear channel");
        let req_path = channel.req_path.clone();
        let ack_path = channel.ack_path.clone();
        let helper = std::thread::spawn(move || {
            use std::io::BufRead as _;
            let req = std::fs::OpenOptions::new().read(true).open(&req_path).expect("open req");
            let mut writer =
                std::fs::OpenOptions::new().write(true).open(&ack_path).expect("open ack");
            writer
                .write_all(format!("{}\n", shell::SUDO_CLEAR_READY).as_bytes())
                .expect("write the ready line");
            writer.flush().expect("flush");
            let mut reader = std::io::BufReader::new(req);
            let mut line = String::new();
            reader.read_line(&mut line).expect("read the first request");
            let first_nonce = line.split_whitespace().next().expect("a nonce").to_owned();
            writer
                .write_all(format!("{first_nonce}\n1\npartial-stderr").as_bytes())
                .expect("write the partial stale block");
            writer.flush().expect("flush");
            std::thread::sleep(Duration::from_millis(2200));
            line.clear();
            reader.read_line(&mut line).expect("read the second request");
            let second_nonce = line.split_whitespace().next().expect("a nonce").to_owned();
            writer
                .write_all(
                    format!("{second_nonce}\n0\n{SUDO_CLEAR_END}{second_nonce}\n").as_bytes(),
                )
                .expect("write the second answer");
            writer.flush().expect("flush");
        });
        let first = channel.request("/bin/true");
        assert!(matches!(first, Err(SudoClearError::Timeout { .. })), "{first:?}");
        assert!(channel.pending.is_empty(), "a timed-out request leaves no pending bytes");
        assert!(channel.block.is_empty(), "a timed-out request leaves no partial block");
        assert_eq!(channel.block_bytes, 0);
        assert!(!channel.block_truncated);
        let second_started = Instant::now();
        let second = channel.request("/bin/true");
        assert!(second.is_ok(), "the next request is not poisoned: {second:?}");
        assert!(
            second_started.elapsed() < Duration::from_secs(2),
            "the follow-up answered promptly: {:?}",
            second_started.elapsed()
        );
        helper.join().expect("the helper thread joins");
    }

    /// **A complete stale answer block arriving before the fresh answer does
    /// not poison it**: a timed-out request's helper still writes its whole
    /// block later, and the fresh block behind it must still answer.
    #[test]
    fn a_complete_stale_block_before_the_fresh_answer_does_not_poison_it() {
        let mut channel = SudoClear::open().expect("a clear channel");
        let stale = "stale-nonce";
        let fresh = "fresh-nonce";
        let bytes = format!(
            "{stale}\n1\nstale stderr\n{SUDO_CLEAR_END}{stale}\n\
             {fresh}\n0\n{SUDO_CLEAR_END}{fresh}\n"
        );
        channel.pending.extend_from_slice(bytes.as_bytes());
        let result = channel.drain(fresh, "/bin/sudo");
        match result {
            Some(Ok(())) => {}
            other => panic!("the fresh answer completed after the stale block: {other:?}"),
        }
        assert!(channel.block.is_empty(), "no partial block is left behind");
        assert_eq!(channel.block_bytes, 0);
        assert!(!channel.block_truncated);
    }

    /// **An unterminated stderr line over the cap is discarded** while the
    /// pending buffer stays bounded, and the block is marked truncated.
    #[test]
    fn an_unterminated_line_over_the_cap_is_discarded_and_marked_truncated() {
        let mut channel = SudoClear::open().expect("a clear channel");
        let nonce = "nonce-1";
        channel.pending.extend_from_slice(nonce.as_bytes());
        channel.pending.extend_from_slice(b"\n1\n");
        assert!(channel.drain(nonce, "/bin/sudo").is_none());
        let huge = vec![b'a'; SUDO_CLEAR_STDERR_MAX + 4096];
        channel.pending.extend_from_slice(&huge);
        assert!(channel.drain(nonce, "/bin/sudo").is_none());
        assert!(
            channel.pending.len() <= SUDO_CLEAR_STDERR_MAX,
            "pending stays bounded: {}",
            channel.pending.len()
        );
        channel.pending.extend_from_slice(b"tail\n");
        channel.pending.extend_from_slice(format!("{SUDO_CLEAR_END}{nonce}\n").as_bytes());
        let result = channel.drain(nonce, "/bin/sudo").expect("the block completed");
        match result {
            Err(SudoClearError::Failed { stderr, .. }) => {
                assert_eq!(stderr, "(stderr truncated)", "the tail fragment is gone: {stderr:?}");
            }
            other => panic!("expected a truncated failure, got {other:?}"),
        }
    }

    /// **A stderr line equal to the bare sentinel is stderr, not the end**:
    /// the sentinel line carries the request's nonce.
    #[test]
    fn a_stderr_line_equal_to_the_bare_sentinel_does_not_end_the_block() {
        let mut channel = SudoClear::open().expect("a clear channel");
        let nonce = "nonce-7";
        channel.pending.extend_from_slice(nonce.as_bytes());
        channel.pending.extend_from_slice(b"\n1\n");
        channel.pending.extend_from_slice(SUDO_CLEAR_END.as_bytes());
        channel.pending.push(b'\n');
        assert!(
            channel.drain(nonce, "/bin/sudo").is_none(),
            "the bare sentinel line did not end the block"
        );
        channel.pending.extend_from_slice(b"after\n");
        channel.pending.extend_from_slice(format!("{SUDO_CLEAR_END}{nonce}\n").as_bytes());
        let result =
            channel.drain(nonce, "/bin/sudo").expect("the nonce-bound sentinel ended the block");
        match result {
            Err(SudoClearError::Failed { stderr, .. }) => {
                assert_eq!(stderr, format!("{SUDO_CLEAR_END}\nafter"));
            }
            other => panic!("expected the block with the sentinel kept in stderr, got {other:?}"),
        }
    }

    /// **A stale partial block without its sentinel before the fresh nonce
    /// does not poison the fresh answer**: while no block is open, lines are
    /// ignored unless they are the current request's nonce line.
    #[test]
    fn a_stale_partial_block_without_its_sentinel_before_the_fresh_nonce_is_ignored() {
        let mut channel = SudoClear::open().expect("a clear channel");
        let stale = "stale-nonce";
        let fresh = "fresh-nonce";
        let bytes = format!(
            "{stale}\n1\nstale partial stderr\n\
             {fresh}\n0\n{SUDO_CLEAR_END}{fresh}\n"
        );
        channel.pending.extend_from_slice(bytes.as_bytes());
        match channel.drain(fresh, "/bin/sudo") {
            Some(Ok(())) => {}
            other => panic!("the fresh answer completed after the stale partial block: {other:?}"),
        }
        assert!(channel.block.is_empty(), "no partial block is left behind");
        assert_eq!(channel.block_bytes, 0);
        assert!(!channel.block_truncated);
    }

    /// **A mismatched-suffix sentinel inside an open fresh block does not
    /// end it**: the fresh answer still returns, and the mismatched sentinel
    /// line is dropped rather than appended to stderr.
    #[test]
    fn a_mismatched_suffix_sentinel_inside_the_fresh_block_is_dropped() {
        let mut channel = SudoClear::open().expect("a clear channel");
        let fresh = "fresh-nonce";
        let bytes = format!(
            "{fresh}\n1\nfirst stderr\n{SUDO_CLEAR_END}stale-nonce\n\
             second stderr\n{SUDO_CLEAR_END}{fresh}\n"
        );
        channel.pending.extend_from_slice(bytes.as_bytes());
        let result = channel.drain(fresh, "/bin/sudo");
        match result {
            Some(Err(SudoClearError::Failed { stderr, .. })) => {
                assert_eq!(
                    stderr, "first stderr\nsecond stderr",
                    "the mismatched sentinel line was dropped from stderr"
                );
            }
            other => panic!("expected the fresh failure block, got {other:?}"),
        }
        assert!(channel.block.is_empty(), "the fresh block ended on its own sentinel");
    }

    /// **A stale bare sentinel before any block is ignored**: a bare
    /// sentinel opens nothing and does not poison the fresh answer.
    #[test]
    fn a_stale_bare_sentinel_before_a_block_is_ignored() {
        let mut channel = SudoClear::open().expect("a clear channel");
        let fresh = "fresh-nonce";
        let bytes = format!("{SUDO_CLEAR_END}\n{fresh}\n0\n{SUDO_CLEAR_END}{fresh}\n");
        channel.pending.extend_from_slice(bytes.as_bytes());
        match channel.drain(fresh, "/bin/sudo") {
            Some(Ok(())) => {}
            other => panic!("the fresh answer completed after the bare sentinel: {other:?}"),
        }
        assert!(channel.block.is_empty(), "no partial block is left behind");
    }

    /// **A bare sentinel in the status position is the status line if the
    /// status line is still missing**: the bare sentinel carries no suffix
    /// and ends no block, so it is pushed as the block's second line and the
    /// following `0` becomes stderr; the status parses as `-1` and the block
    /// completes and empties.
    #[test]
    fn a_bare_sentinel_in_the_status_position_is_the_missing_status_line() {
        let mut channel = SudoClear::open().expect("a clear channel");
        let fresh = "fresh-nonce";
        let bytes = format!("{fresh}\n{SUDO_CLEAR_END}\n0\n{SUDO_CLEAR_END}{fresh}\n");
        channel.pending.extend_from_slice(bytes.as_bytes());
        match channel.drain(fresh, "/bin/sudo") {
            Some(Err(SudoClearError::Failed { status, stderr, .. })) => {
                assert_eq!(status, -1, "the unparseable bare sentinel is the status line");
                assert_eq!(stderr, "0", "the line after the bare sentinel is stderr");
            }
            other => panic!("expected the bare sentinel as status line, got {other:?}"),
        }
        assert!(channel.block.is_empty(), "the block completed and was emptied");
    }

    /// A child that overruns its wait bound is killed and reported.
    #[test]
    fn wait_child_bounded_kills_a_child_that_overruns() {
        let sleep = ["/bin/sleep", "/usr/bin/sleep"]
            .into_iter()
            .find(|candidate| Path::new(candidate).exists())
            .expect("a sleep binary");
        let child = std::process::Command::new(sleep).arg("5").spawn().expect("spawn sleep");
        let started = Instant::now();
        let error = wait_child_bounded(child, "sleep", Duration::from_millis(100))
            .expect_err("the overrun is reported");
        assert!(error.contains("sleep"), "{error}");
        assert!(error.contains("did not finish"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(1), "bounded: {:?}", started.elapsed());
    }

    /// **The wrapper assigns none of the seat's own variables and adds no
    /// variable of its own.** `req`, `ack` and `orig_shlvl` are ordinary
    /// inherited names the wrapper must leave alone, the exported variables
    /// survive into a child process, no `_forge_` helper variable leaks, and
    /// the wrapped shell sees the same `SHLVL` a direct spawn of the same
    /// shell with the same env does - both when the seat carries one and when
    /// it does not.
    #[test]
    fn the_wrapper_keeps_the_seats_own_environment_and_shlvl() {
        for shlvl in [Some("7"), None] {
            let home = tempfile::tempdir().expect("tempdir");
            let mut env = HashMap::new();
            env.insert("HOME".to_owned(), home.path().display().to_string());
            env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
            env.insert("req".to_owned(), "user-req".to_owned());
            env.insert("ack".to_owned(), "user-ack".to_owned());
            env.insert("orig_shlvl".to_owned(), "user-shlvl".to_owned());
            if let Some(shlvl) = shlvl {
                env.insert("SHLVL".to_owned(), shlvl.to_owned());
            }
            // **The reference is the same shell spawned directly with the
            // same env**: /bin/sh implementations differ on whether they
            // touch SHLVL (bash-as-sh adjusts it, dash leaves it), so the
            // only host-independent question is whether the wrapper changed
            // what the shell would have seen anyway. The terminal's spawn
            // inherits forge's own environment too, so the direct spawn does
            // the same rather than clearing it.
            let direct = std::process::Command::new("/bin/bash")
                .args(["--noprofile", "--norc", "-c", "printf 'SHLVL:%s' \"$SHLVL\""])
                .envs(&env)
                .output()
                .expect("a direct shell spawn");
            let direct_text = String::from_utf8_lossy(&direct.stdout);
            let direct_shlvl = direct_text
                .strip_prefix("SHLVL:")
                .unwrap_or_else(|| panic!("the direct shell printed {direct_text:?}"));
            let mut shell_env = config("/bin/bash");
            shell_env.env = env;
            let terminal = Terminal::spawn(&shell_env).expect("a terminal");
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && terminal.screen().text.trim().is_empty() {
                std::thread::sleep(Duration::from_millis(20));
            }
            terminal
                .write_text("echo \"WRAP:$req:$ack:$orig_shlvl:$SHLVL\"\r")
                .expect("write the echo");
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut text = String::new();
            while Instant::now() < deadline {
                text = terminal.screen().text;
                if text.contains("WRAP:") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let expected = format!("WRAP:user-req:user-ack:user-shlvl:{direct_shlvl}");
            assert!(
                text.contains(&expected),
                "the shell sees the seat's own variables and the direct spawn's SHLVL \
                 (SHLVL={shlvl:?}): expected {expected:?} in {text:?}"
            );
            terminal
                .write_text(
                    "/bin/sh -c 'echo \"CHILD:$req:$ack:$orig_shlvl:$SHLVL\"; \
                     echo \"R=${_forge_req:-none} A=${_forge_ack:-none}\"'\r",
                )
                .expect("write the child probe");
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                text = terminal.screen().text;
                if text.contains("CHILD:") && text.contains("R=none A=none") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(
                text.contains("CHILD:user-req:user-ack:user-shlvl:"),
                "the exported variables survive into a child process: {text:?}"
            );
            assert!(
                text.contains("R=none A=none"),
                "the wrapper exports no helper variable: {text:?}"
            );
            terminal.close();
        }
    }
}
