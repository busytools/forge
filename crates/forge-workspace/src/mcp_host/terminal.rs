//! The workspace side of the terminal family: the production facade the
//! tools call, over the seat's terminal registry.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use forge_primitives::SessionSlot;
use forge_primitives::browser::{HandOffEnding, HandOffSource};
use forge_primitives::terminal::{TerminalExit, TerminalState};
use forge_terminal::Key;
use forge_terminal::tools::facade::{
    OpenAnswer, OpenRequest, ReadAnswer, RunAnswer, TerminalFacade, WaitAnswer, WaitUntil,
};
use tokio::time::{Instant, timeout};

use crate::terminal::{TerminalEntry, wire_state};
use crate::workspace::Workspace;

/// Production impl: the workspace's registry.
pub struct ProdTerminalFacade {
    workspace: std::sync::Weak<Workspace>,
}

impl ProdTerminalFacade {
    pub fn from_workspace(workspace: &Arc<Workspace>) -> Arc<dyn TerminalFacade> {
        Arc::new(Self { workspace: Arc::downgrade(workspace) })
    }

    fn workspace(&self) -> Result<Arc<Workspace>, String> {
        self.workspace
            .upgrade()
            .ok_or_else(|| "the workspace went away before the call was staged".to_owned())
    }
}

#[async_trait]
impl TerminalFacade for ProdTerminalFacade {
    async fn open(&self, seat: &SessionSlot, request: OpenRequest) -> Result<OpenAnswer, String> {
        let workspace = self.workspace()?;
        // **The screen and the PTY are the person's while a hand-off is
        // parked.** A parallel call or a subagent must not read their typing
        // or type into their prompt.
        refuse_when_held(&workspace, seat)?;
        let entry = match request.cwd.as_deref() {
            Some(cwd) if !cwd.trim().is_empty() => {
                // A cwd names where the terminal is spawned, and a terminal is
                // per seat: a different cwd on an open terminal would need a
                // second one, and a seat has one.
                if workspace.terminal_if_any(seat).is_some() {
                    workspace.terminal_for(seat)?
                } else {
                    workspace.spawn_terminal_at(seat, Some(PathBuf::from(cwd)))?
                }
            }
            _ => workspace.terminal_for(seat)?,
        };
        if let (Some(cols), Some(rows)) = (request.cols, request.rows) {
            entry.terminal.resize(cols, rows).map_err(|error| error.to_string())?;
        }
        if let Some(command) = request.command.filter(|command| !command.trim().is_empty()) {
            wait_ready(&entry).await;
            entry.terminal.write_text(&command).map_err(|error| error.to_string())?;
            entry.terminal.write_keys(&[Key::Enter]).map_err(|error| error.to_string())?;
        }
        let screen = entry.terminal.screen();
        Ok(OpenAnswer {
            id: entry.id,
            screen: screen.text,
            cols: screen.cols,
            rows: screen.rows,
            shell: entry.terminal.shell().to_owned(),
            cwd: entry.terminal.cwd().display().to_string(),
        })
    }

    async fn write(
        &self,
        seat: &SessionSlot,
        id: u16,
        text: Option<String>,
        keys: Vec<Key>,
    ) -> Result<TerminalState, String> {
        let workspace = self.workspace()?;
        refuse_when_held(&workspace, seat)?;
        let entry = workspace.terminal_by_id(seat, id)?;
        // **An agent's write takes the keyboard from the person.** The holder
        // hears it through the control stream, and the write lands rather than
        // being refused: a tool call that cannot act is a dead end for the
        // session.
        entry.clear_control();
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            entry.terminal.write_text(&text).map_err(|error| error.to_string())?;
        }
        if !keys.is_empty() {
            entry.terminal.write_keys(&keys).map_err(|error| error.to_string())?;
        }
        Ok(wire_state(entry.terminal.state()))
    }

    async fn read(
        &self,
        seat: &SessionSlot,
        id: u16,
        since: Option<u64>,
        max_lines: usize,
        max_bytes: usize,
    ) -> Result<ReadAnswer, String> {
        let workspace = self.workspace()?;
        refuse_when_held(&workspace, seat)?;
        let entry = workspace.terminal_by_id(seat, id)?;
        let read = entry.terminal.read(since, max_lines, max_bytes);
        Ok(ReadAnswer {
            text: read.text,
            cursor: read.cursor,
            cols: read.cols,
            rows: read.rows,
            state: wire_state(entry.terminal.state()),
            truncated: read.truncated,
        })
    }

    async fn wait(
        &self,
        seat: &SessionSlot,
        id: u16,
        until: WaitUntil,
        timeout_ms: u64,
    ) -> Result<WaitAnswer, String> {
        let workspace = self.workspace()?;
        refuse_when_held(&workspace, seat)?;
        let entry = workspace.terminal_by_id(seat, id)?;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        // **The entry check is not enough**: the person can take the screen
        // while this polls it, and a wait that kept reading would return
        // what they type.
        let blind = Some((workspace.as_ref(), seat));
        let matched = match until {
            WaitUntil::Exit => wait_exit(&entry, deadline, blind).await?,
            WaitUntil::Quiet => wait_quiet(&entry, deadline, blind).await?,
            WaitUntil::Pattern(pattern) => wait_pattern(&entry, &pattern, deadline, blind).await?,
        };
        // **The last gap is a gap too**: a park that lands after the loop's
        // final check must not get this read.
        refuse_when_held(&workspace, seat)?;
        let read = entry.terminal.read(None, 200, 32 * 1024);
        Ok(WaitAnswer {
            matched,
            text: read.text,
            cursor: read.cursor,
            state: wire_state(entry.terminal.state()),
        })
    }

    async fn resize(
        &self,
        seat: &SessionSlot,
        id: u16,
        cols: u16,
        rows: u16,
    ) -> Result<(), String> {
        let workspace = self.workspace()?;
        refuse_when_held(&workspace, seat)?;
        let entry = workspace.terminal_by_id(seat, id)?;
        entry.terminal.resize(cols, rows).map_err(|error| error.to_string())
    }

    async fn close(&self, seat: &SessionSlot, id: u16) -> Result<Option<TerminalExit>, String> {
        let workspace = self.workspace()?;
        refuse_when_held(&workspace, seat)?;
        let entry = workspace.terminal_by_id(seat, id)?;
        entry.terminal.close();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && entry.terminal.is_alive() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if entry.terminal.is_alive() {
            // **A close that did not take is said, not reported as ok.** The
            // entry stays so the next call can try again or read the screen.
            return Err("the terminal's shell did not exit within 2 s; it is still open".to_owned());
        }
        let exit = entry
            .terminal
            .shell_exit()
            .map(|exit| TerminalExit { code: exit.code, signal: exit.signal });
        workspace.close_terminal(seat);
        Ok(exit)
    }

    async fn hand_off(
        &self,
        seat: &SessionSlot,
        id: u16,
        reason: &str,
    ) -> Result<HandOffEnding, String> {
        let workspace = self.workspace()?;
        if workspace.terminal_held(seat) {
            return Err("a hand-off is already parked on this terminal".to_owned());
        }
        // **The park takes the keyboard** (under its own lock) from a person
        // who holds it; the ending hands the agent the keyboard back.
        let (parked, answer) = workspace.register_terminal_hand_off(seat, id, reason)?;
        let guard =
            ResolveOnDrop { workspace: Arc::clone(&workspace), id: parked, caller: seat.clone() };
        let ending = answer
            .await
            .map_err(|_| "no attached client can show the terminal hand-off".to_owned())?;
        drop(guard);
        Ok(ending)
    }

    async fn run(
        &self,
        seat: &SessionSlot,
        command: &str,
        cwd: Option<String>,
        timeout_ms: u64,
    ) -> Result<RunAnswer, String> {
        let workspace = self.workspace()?;
        refuse_when_held(&workspace, seat)?;
        let entry = workspace.spawn_terminal_for_run(
            seat,
            cwd.filter(|cwd| !cwd.trim().is_empty()).map(PathBuf::from),
        )?;
        // **Guaranteed close on every path**: the guard ends the process group
        // even when a write or a read fails, so no terminal leaks.
        let guard = CloseOnDrop { terminal: Arc::clone(&entry.terminal) };
        wait_ready(&entry).await;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        entry.terminal.write_text(command).map_err(|error| error.to_string())?;
        entry.terminal.write_keys(&[Key::Enter]).map_err(|error| error.to_string())?;
        let matched = wait_exit(&entry, deadline, None).await?;
        let read = entry.terminal.read(None, 500, 64 * 1024);
        let exit = if matched {
            entry
                .terminal
                .state()
                .exit
                .map(|exit| TerminalExit { code: exit.code, signal: exit.signal })
        } else {
            // The timeout killed the process group; the signal is the record.
            entry.terminal.close();
            Some(TerminalExit { code: None, signal: Some(9) })
        };
        drop(guard);
        Ok(RunAnswer { exit, text: read.text, truncated: read.truncated })
    }
}

/// **The screen and the PTY belong to the person while a hand-off is
/// parked.** Every tool that touches either is refused, so a parallel call or
/// a subagent cannot read their typing or write into their prompt.
///
/// **A person's own take-control does not refuse anything**: it is theirs to
/// hold, and a tool that acts takes it back (see `write` and `hand_off`).
fn refuse_when_held(workspace: &Workspace, seat: &SessionSlot) -> Result<(), String> {
    if workspace.terminal_held(seat) {
        return Err(held_error());
    }
    Ok(())
}

fn held_error() -> String {
    "a hand-off is parked on this terminal: the person owns its screen and input until they answer"
        .to_owned()
}

/// The seat a wait is polling, while it may be taken by the person - through
/// a parked hand-off or through a client's take-control. A wait that sees it
/// owned stops rather than reading what they type.
type Blind<'a> = Option<(&'a Workspace, &'a SessionSlot)>;

fn refusal_now(blind: Blind<'_>) -> Option<String> {
    let (workspace, seat) = blind?;
    if workspace.terminal_held(seat) {
        return Some(held_error());
    }
    None
}

/// Resolves a parked hand-off when the awaiting handler goes - a session that
/// died mid-wait, never a decision.
struct ResolveOnDrop {
    workspace: Arc<Workspace>,
    id: uuid::Uuid,
    caller: SessionSlot,
}

impl Drop for ResolveOnDrop {
    fn drop(&mut self) {
        self.workspace.resolve_terminal_hand_off(
            self.id,
            &self.caller,
            forge_primitives::terminal::TerminalHandOffAnswer {
                ending: HandOffEnding::Abandoned,
                source: HandOffSource::Abandoned,
                client: None,
            },
        );
    }
}

/// Closes a terminal when the run's work is over, whatever path it took.
struct CloseOnDrop {
    terminal: Arc<forge_terminal::Terminal>,
}

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.terminal.close();
    }
}

/// Wait until the shell has drawn something, so a typed command reaches a
/// ready line editor rather than being buffered before its prompt exists.
async fn wait_ready(entry: &TerminalEntry) {
    let mut output = entry.terminal.subscribe();
    let deadline = Instant::now() + Duration::from_millis(1200);
    loop {
        if !entry.terminal.screen().text.trim().is_empty() {
            return;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        let _ = timeout(left.min(Duration::from_millis(50)), output.recv()).await;
    }
}

/// Wait for a command to finish: exact through the marks, the heuristic's
/// quiet prompt otherwise, and the shell's own exit for either.
async fn wait_exit(
    entry: &TerminalEntry,
    deadline: Instant,
    blind: Blind<'_>,
) -> Result<bool, String> {
    let mut states = entry.terminal.state_stream();
    loop {
        if let Some(why) = refusal_now(blind) {
            return Err(why);
        }
        if !entry.terminal.is_alive() {
            return Ok(true);
        }
        let state = entry.terminal.state();
        let finished = match state.source {
            forge_terminal::Source::Exact => !state.running && state.exit.is_some(),
            forge_terminal::Source::Heuristic => {
                !state.running
                    && state
                        .input_expected
                        .as_ref()
                        .is_some_and(|expected| expected.kind == forge_terminal::InputKind::Prompt)
            }
        };
        if finished {
            return Ok(true);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        let _ = timeout(left.min(Duration::from_millis(50)), states.changed()).await;
    }
}

/// Wait until no output has arrived for the quiet window.
async fn wait_quiet(
    entry: &TerminalEntry,
    deadline: Instant,
    blind: Blind<'_>,
) -> Result<bool, String> {
    let mut output = entry.terminal.subscribe();
    loop {
        if let Some(why) = refusal_now(blind) {
            return Err(why);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        let window = Duration::from_millis(300);
        match timeout(window.min(left), output.recv()).await {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => return Ok(true),
            Err(_) if left >= window => return Ok(true),
            Err(_) => return Ok(false),
        }
    }
}

/// Wait until the screen contains `pattern`.
async fn wait_pattern(
    entry: &TerminalEntry,
    pattern: &str,
    deadline: Instant,
    blind: Blind<'_>,
) -> Result<bool, String> {
    let mut output = entry.terminal.subscribe();
    loop {
        if let Some(why) = refusal_now(blind) {
            return Err(why);
        }
        if entry.terminal.screen().text.contains(pattern) {
            return Ok(true);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        let _ = timeout(left.min(Duration::from_millis(100)), output.recv()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_mcp::ToolProvider as _;
    use serde_json::json;

    /// **The timeout's real path, through the producer.** A run that outlives
    /// `timeout_ms` has its process group killed, and the tool answers the
    /// status that death carries: 128 + 9. A synthetic answer cannot catch the
    /// producer changing the signal it reports, so this drives the real facade.
    #[tokio::test]
    async fn a_timed_out_run_answers_exit_137() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        workspace.seed_test_project("test-project", "/tmp");
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let tools = forge_terminal::tools::TerminalTools::new(
            facade,
            SessionSlot::from_str_for_test("caller"),
        );
        let out = tools
            .call("terminal__run", json!({ "command": "sleep 30", "timeout_ms": 400 }))
            .await
            .expect("terminal__run is advertised by the family")
            .expect("the family answers its own tool");
        assert!(out.is_error, "{:?}", out.blocks);
        let text = crate::mcp::test_support::block_text(&out.blocks[0]);
        assert!(text.starts_with("Exit code 137\n"), "{text}");
    }
}
