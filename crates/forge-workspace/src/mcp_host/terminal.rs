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
use tokio::time::{Instant, timeout, timeout_at};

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
        // parked.** The seat's action gate is held from the check through the
        // write and screen read, so a park can land only before or after the
        // whole open, never between its check and what it does.
        let _gate = workspace.lock_terminal_action(seat).await;
        refuse_when_held(&workspace, seat)?;
        let cwd = request.cwd.as_deref().filter(|cwd| !cwd.trim().is_empty()).map(PathBuf::from);
        // **Terminal setup runs on a blocking task**: creating the terminal
        // and its shell shim waits on the filesystem, which must not hold a
        // runtime worker.
        let entry = open_terminal_entry(&workspace, seat, cwd).await?;
        refuse_when_held(&workspace, seat)?;
        if let (Some(cols), Some(rows)) = (request.cols, request.rows) {
            entry.terminal.resize(cols, rows).map_err(|error| error.to_string())?;
        }
        if let Some(command) = request.command.filter(|command| !command.trim().is_empty()) {
            wait_ready(&entry).await;
            refuse_when_held(&workspace, seat)?;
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
        let _gate = workspace.lock_terminal_action(seat).await;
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
        Ok(wire_state(&entry.terminal.state()))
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
        let _gate = workspace.lock_terminal_action(seat).await;
        refuse_when_held(&workspace, seat)?;
        let entry = workspace.terminal_by_id(seat, id)?;
        let read = entry.terminal.read(since, max_lines, max_bytes);
        Ok(ReadAnswer {
            text: read.text,
            cursor: read.cursor,
            cols: read.cols,
            rows: read.rows,
            state: wire_state(&entry.terminal.state()),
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
        // **Exit and Quiet poll ungated**, and `Pattern` takes the seat gate
        // around the refusal check paired with each screen read, never across
        // its poll await; the deadline-expiry refusal checks run without the
        // gate and return no screen read. Every gate wait is bounded by the
        // wait deadline, and a deadline reached before or while the gate is
        // held returns `false` or the held error rather than a late match.
        // The blind check refuses a screen the person owns on each poll, and
        // the final section below takes the gate for its check-and-read so a
        // park cannot land between them.
        let blind = Some((workspace.as_ref(), seat));
        let matched = match until {
            WaitUntil::Exit => wait_exit(&entry, deadline, blind).await?,
            WaitUntil::Quiet => wait_quiet(&entry, deadline, blind).await?,
            WaitUntil::Pattern(pattern) => wait_pattern(&entry, &pattern, deadline, blind).await?,
        };
        // **The last gap is a gap too**: the seat gate covers the final
        // held check and screen read, bounded by the same deadline. If the
        // deadline elapses while another action still holds the gate, the
        // timeout answer keeps the poll loop's `matched` value and returns
        // no screen text and cursor 0 rather than a screen read (the state
        // classification still reads the last screen line, as the poll loops
        // do), after refusing first if a park now holds the seat; a free gate
        // is acquired at once even on an already-elapsed deadline.
        let Ok(gate) = timeout_at(deadline, workspace.lock_terminal_action(seat)).await else {
            refuse_when_held(&workspace, seat)?;
            let state = wire_state(&entry.terminal.state());
            tracing::debug!(
                event_name = "terminal_wait_gate_timeout",
                seat = %seat.display(),
                terminal = id,
                matched,
                "a terminal wait timed out while another action held the seat gate; the screen \
                 was not read"
            );
            return Ok(WaitAnswer { matched, text: String::new(), cursor: 0, state });
        };
        let _gate = gate;
        refuse_when_held(&workspace, seat)?;
        let read = entry.terminal.read(None, 200, 32 * 1024);
        Ok(WaitAnswer {
            matched,
            text: read.text,
            cursor: read.cursor,
            state: wire_state(&entry.terminal.state()),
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
        let _gate = workspace.lock_terminal_action(seat).await;
        refuse_when_held(&workspace, seat)?;
        let entry = workspace.terminal_by_id(seat, id)?;
        entry.terminal.resize(cols, rows).map_err(|error| error.to_string())
    }

    async fn close(&self, seat: &SessionSlot, id: u16) -> Result<Option<TerminalExit>, String> {
        let workspace = self.workspace()?;
        let entry = {
            // **The gate covers the close itself only**: the wait for the
            // shell to die below is not the person's screen work and must not
            // hold the seat against a hand-off.
            let _gate = workspace.lock_terminal_action(seat).await;
            refuse_when_held(&workspace, seat)?;
            let entry = workspace.terminal_by_id(seat, id)?;
            entry.terminal.close();
            entry
        };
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
        // **The park takes the keyboard** (under its own lock) from a person
        // who holds it; the ending hands the agent the keyboard back. The
        // gate covers registration only, never the wait for the person.
        let (parked, answer) = {
            let _gate = workspace.lock_terminal_action(seat).await;
            workspace.register_terminal_hand_off(seat, id, reason)?
        };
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
        // **The gate covers the spawn, the wait for the prompt and the
        // typing**, so a park cannot land between the check and the write;
        // it is released before the wait for the command's exit.
        let gate = workspace.lock_terminal_action(seat).await;
        refuse_when_held(&workspace, seat)?;
        let cwd = cwd.filter(|cwd| !cwd.trim().is_empty()).map(PathBuf::from);
        let entry = {
            let workspace = Arc::clone(&workspace);
            let seat = seat.clone();
            tokio::task::spawn_blocking(move || workspace.spawn_terminal_for_run(&seat, cwd))
                .await
                .map_err(|error| format!("the terminal could not be opened: {error}"))??
        };
        // **Guaranteed close on every path**: the guard ends the process group
        // even when a write or a read fails, so no terminal leaks.
        let guard = CloseOnDrop { terminal: Arc::clone(&entry.terminal) };
        // **Defensive**: the seat gate is held across the spawn and the wait
        // for the prompt, so no park can land here; the check stays in case
        // the gate's scope narrows.
        refuse_when_held(&workspace, seat)?;
        wait_ready(&entry).await;
        refuse_when_held(&workspace, seat)?;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        entry.terminal.write_text(command).map_err(|error| error.to_string())?;
        entry.terminal.write_keys(&[Key::Enter]).map_err(|error| error.to_string())?;
        drop(gate);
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

/// Open the seat's terminal on a blocking task, returning an existing live
/// terminal or spawning one in `cwd` when given.
async fn open_terminal_entry(
    workspace: &Arc<Workspace>,
    seat: &SessionSlot,
    cwd: Option<PathBuf>,
) -> Result<Arc<TerminalEntry>, String> {
    let workspace = Arc::clone(workspace);
    let seat = seat.clone();
    tokio::task::spawn_blocking(move || match cwd {
        Some(cwd) => {
            // A cwd names where the terminal is spawned, and a terminal is
            // per seat: a different cwd on an open terminal would need a
            // second one, and a seat has one.
            if workspace.terminal_if_any(&seat).is_some() {
                workspace.terminal_for(&seat)
            } else {
                workspace.spawn_terminal_at(&seat, Some(cwd))
            }
        }
        None => workspace.terminal_for(&seat),
    })
    .await
    .map_err(|error| format!("the terminal could not be opened: {error}"))?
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
    "a terminal hand-off is parked or still finishing on this terminal: the person owns its \
     screen and input until it ends"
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
            forge_terminal::Source::Heuristic => !state.running,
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

/// Wait until the screen contains `pattern`. **The refusal check paired
/// with the screen read holds the seat gate** so a park cannot land between
/// them; the deadline-expiry refusal checks run without the gate and return
/// no screen read, and the poll await between iterations runs ungated. Each
/// gate wait is bounded by the wait deadline: a deadline reached before or
/// while the gate is held returns `false` (or the held error when a park now
/// holds the seat) rather than accepting a match observed after the
/// deadline.
async fn wait_pattern(
    entry: &TerminalEntry,
    pattern: &str,
    deadline: Instant,
    blind: Blind<'_>,
) -> Result<bool, String> {
    let mut output = entry.terminal.subscribe();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            if let Some(why) = refusal_now(blind) {
                return Err(why);
            }
            return Ok(false);
        }
        let matched = {
            let _gate = match blind {
                Some((workspace, seat)) => {
                    if let Ok(gate) = timeout(left, workspace.lock_terminal_action(seat)).await {
                        Some(gate)
                    } else {
                        if let Some(why) = refusal_now(blind) {
                            return Err(why);
                        }
                        return Ok(false);
                    }
                }
                None => None,
            };
            if let Some(why) = refusal_now(blind) {
                return Err(why);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            entry.terminal.screen().text.contains(pattern)
        };
        if matched {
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
    use forge_tools::native::host::HostToolProvider as _;
    use serde_json::json;

    /// The last non-empty line the shell drew, used as a pattern already
    /// present on the screen.
    fn prompt_line(entry: &TerminalEntry) -> String {
        entry
            .terminal
            .screen()
            .text
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .expect("the shell drew a prompt line")
            .trim()
            .to_owned()
    }

    /// Yield the current thread until spawned tasks have run to their next
    /// await (the held seat gate), bounded so a bug cannot hang the test.
    async fn settle() {
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
    }

    /// **The timeout's real path, through the producer.** A run that outlives
    /// `timeout_ms` has its process group killed, and the tool answers the
    /// status that death carries: 128 + 9. A synthetic answer cannot catch the
    /// producer changing the signal it reports, so this drives the real facade.
    #[tokio::test]
    async fn a_timed_out_run_answers_exit_137() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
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

    /// **A markless shell finishes a run through the heuristic arm**: the
    /// exact arm waits for a mark's exit, while the heuristic finishes on
    /// `!state.running`.
    #[tokio::test]
    async fn a_markless_shell_finishes_a_run_on_the_heuristic_not_running_state() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/sh");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let answer =
            facade.run(&slot, "echo HEURISTIC_DONE", None, 5_000).await.expect("the run answers");
        assert!(answer.text.contains("HEURISTIC_DONE"), "{:?}", answer.text);
        assert_eq!(
            answer.exit, None,
            "the heuristic arm finished on !state.running; the exact arm would wait out \
             the 5 s timeout and answer signal 9"
        );
    }

    /// **The seat's action gate serializes a park with an action in flight**:
    /// a hand-off cannot register while the gate is held, and registers once
    /// the gate is freed.
    #[tokio::test]
    async fn a_hand_off_cannot_register_while_an_action_holds_the_seat_gate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = crate::terminal::test_support::fake_sudo_env(
            dir.path(),
            crate::terminal::test_support::Clear::Normal,
        );
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        // **Warm the fake sudo script**: macOS's first-run validation of a
        // newly created executable path takes about half a second, and under
        // parallel load that can press the 2 s clear timeout, so the test
        // warms the fake sudo before the resolution clears.
        let log = dir.path().join("sudo.log");
        crate::terminal::test_support::wait_for_shell(&entry).await;
        entry.terminal.write_text("sudo true\r").expect("type sudo");
        crate::terminal::test_support::wait_for_log(&log, 1).await;
        crate::terminal::test_support::wait_for_shell(&entry).await;
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let gate = workspace.lock_terminal_action(&slot).await;
        let task = {
            let facade = Arc::clone(&facade);
            let slot = slot.clone();
            let id = entry.id;
            tokio::spawn(async move { facade.hand_off(&slot, id, "the sudo password").await })
        };
        // Let the hand-off task run to the held gate; it must stay waiting.
        settle().await;
        assert!(!task.is_finished(), "the hand-off task finished while the gate was held");
        assert!(
            !workspace.terminal_held(&slot),
            "a park registered while an action held the seat gate"
        );
        drop(gate);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !workspace.terminal_held(&slot) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the park registered once the gate freed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let id = workspace
            .terminal_handoffs
            .lock()
            .iter()
            .map(|(id, _)| *id)
            .next()
            .expect("a parked hand-off");
        assert!(workspace.resolve_terminal_hand_off(
            id,
            &slot,
            forge_primitives::terminal::TerminalHandOffAnswer {
                ending: HandOffEnding::Done,
                source: HandOffSource::Unstated,
                client: None,
            },
        ));
        let ending = task.await.expect("the hand-off task joins").expect("an ending");
        assert_eq!(ending, HandOffEnding::Done);
        workspace.close_terminal(&slot);
    }

    /// **`wait_pattern` takes the seat gate for the refusal check paired
    /// with each screen read**: an action holding the gate keeps a matching
    /// pattern wait from reading the screen until the gate frees, and the
    /// wait answers once it is released.
    #[tokio::test]
    async fn a_pattern_wait_waits_for_the_seat_gate_before_reading_the_screen() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        crate::terminal::test_support::wait_for_shell(&entry).await;
        let pattern = prompt_line(&entry);
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let gate = workspace.lock_terminal_action(&slot).await;
        let task = {
            let facade = Arc::clone(&facade);
            let slot = slot.clone();
            let id = entry.id;
            tokio::spawn(
                async move { facade.wait(&slot, id, WaitUntil::Pattern(pattern), 2_000).await },
            )
        };
        settle().await;
        assert!(!task.is_finished(), "wait read the screen while an action held the seat gate");
        drop(gate);
        let answer = task.await.expect("the wait joins").expect("the wait answers");
        assert!(answer.matched, "the prompt pattern matched once the gate freed");
        workspace.close_terminal(&slot);
    }

    /// **`wait_pattern`'s per-iteration gate is real**: with the pattern
    /// already on screen, a direct `wait_pattern` call must stay pending
    /// while an action holds the gate and match once it is released. Unlike
    /// the facade test above, this is not masked by `wait`'s final gate.
    #[tokio::test]
    async fn wait_pattern_holds_the_seat_gate_for_its_screen_read() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        crate::terminal::test_support::wait_for_shell(&entry).await;
        let pattern = prompt_line(&entry);
        let gate = workspace.lock_terminal_action(&slot).await;
        let deadline = Instant::now() + Duration::from_secs(5);
        let wait = wait_pattern(&entry, &pattern, deadline, Some((workspace.as_ref(), &slot)));
        tokio::pin!(wait);
        tokio::select! {
            biased;
            result = &mut wait => {
                panic!("wait_pattern finished while the seat gate was held: {result:?}")
            }
            () = async {
                for _ in 0..32 {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
        drop(gate);
        let matched = tokio::time::timeout(Duration::from_secs(2), &mut wait)
            .await
            .expect("wait_pattern finishes once the gate is released")
            .expect("wait_pattern answers");
        assert!(matched, "the pattern matched once the gate freed");
        workspace.close_terminal(&slot);
    }

    /// **A park registered while a wait polls surfaces the held error**: the
    /// wait's per-poll refusal check stops it rather than reading the
    /// person's screen.
    #[tokio::test]
    async fn a_wait_refuses_when_a_park_registers_while_it_polls() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        crate::terminal::test_support::wait_for_shell(&entry).await;
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let task = {
            let facade = Arc::clone(&facade);
            let slot = slot.clone();
            let id = entry.id;
            tokio::spawn(async move {
                facade
                    .wait(
                        &slot,
                        id,
                        WaitUntil::Pattern("NO_SUCH_PATTERN_FOR_THIS_WAIT".to_owned()),
                        5_000,
                    )
                    .await
            })
        };
        settle().await;
        let (_parked, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let error = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("the wait sees the park on its next poll")
            .expect("the wait task joins")
            .expect_err("a park registered while waiting refuses the wait");
        assert!(error.contains("parked or still finishing on this terminal"), "{error}");
        drop(answer);
        workspace.close_terminal(&slot);
    }

    /// **`wait` holds the seat gate around the final read**: a wait whose
    /// poll loop already finished blocks before its final check and screen
    /// read while an action holds the gate.
    #[tokio::test]
    async fn a_finished_wait_waits_for_the_seat_gate_before_its_final_read() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        entry.terminal.write_text("exit\r").expect("exit the shell");
        crate::terminal::test_support::wait_for_exit(&entry).await;
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let gate = workspace.lock_terminal_action(&slot).await;
        let task = {
            let facade = Arc::clone(&facade);
            let slot = slot.clone();
            let id = entry.id;
            tokio::spawn(async move { facade.wait(&slot, id, WaitUntil::Exit, 1_000).await })
        };
        settle().await;
        assert!(!task.is_finished(), "the final wait read ran while an action held the seat gate");
        drop(gate);
        let answer = task.await.expect("the wait joins").expect("the wait answers");
        assert!(answer.matched, "the dead shell's exit matched once the gate freed");
        workspace.close_terminal(&slot);
    }

    /// **A pattern wait cannot match from a screen read after its deadline**:
    /// a gate held past `timeout_ms` returns the timeout answer - matched
    /// false, empty text, cursor 0, with the terminal state still present -
    /// rather than a late match from the screen the pattern is already on.
    #[tokio::test]
    async fn a_pattern_wait_bounded_by_its_timeout_does_not_match_from_a_late_screen_read() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        crate::terminal::test_support::wait_for_shell(&entry).await;
        let pattern = prompt_line(&entry);
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let gate = workspace.lock_terminal_action(&slot).await;
        let answer = tokio::time::timeout(
            Duration::from_secs(2),
            facade.wait(&slot, entry.id, WaitUntil::Pattern(pattern), 50),
        )
        .await
        .expect("the wait is bounded by its timeout while the gate is held")
        .expect("the wait answers");
        assert!(!answer.matched, "a match observed after the deadline was reported: {answer:?}");
        assert!(answer.text.is_empty(), "the timeout answer read the screen: {:?}", answer.text);
        assert_eq!(answer.cursor, 0);
        drop(gate);
        workspace.close_terminal(&slot);
    }

    /// **A wait returns at its deadline while another action holds the seat
    /// gate**: the unmatched Pattern wait's gate waits are bounded by the
    /// wait deadline, so it answers promptly with matched false instead of
    /// blocking past timeout.
    #[tokio::test]
    async fn an_unmatched_wait_returns_at_its_timeout_while_the_gate_is_held() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        crate::terminal::test_support::wait_for_shell(&entry).await;
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let gate = workspace.lock_terminal_action(&slot).await;
        let answer = tokio::time::timeout(
            Duration::from_secs(1),
            facade.wait(
                &slot,
                entry.id,
                WaitUntil::Pattern("NO_SUCH_PATTERN_FOR_THIS_WAIT".to_owned()),
                50,
            ),
        )
        .await
        .expect("the wait returns at its deadline while the seat gate is held")
        .expect("the wait answers");
        assert!(!answer.matched, "{answer:?}");
        drop(gate);
        workspace.close_terminal(&slot);
    }

    /// **A timeout with a free gate still reads the screen**: the final
    /// gate acquisition does not skip a read that is already available.
    #[tokio::test]
    async fn a_pattern_wait_timeout_with_a_free_gate_still_returns_the_screen_text() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        crate::terminal::test_support::wait_for_shell(&entry).await;
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let answer = tokio::time::timeout(
            Duration::from_secs(2),
            facade.wait(
                &slot,
                entry.id,
                WaitUntil::Pattern("NO_SUCH_PATTERN_FOR_THIS_WAIT".to_owned()),
                50,
            ),
        )
        .await
        .expect("the wait answers")
        .expect("the wait answers");
        assert!(!answer.matched, "{answer:?}");
        assert!(
            !answer.text.is_empty(),
            "the timeout path still returns the screen text on a free gate"
        );
        workspace.close_terminal(&slot);
    }

    /// **An open is refused while a hand-off is parked**: the screen and the
    /// PTY belong to the person, and the refusal says parked or still
    /// finishing because the clearing window holds the seat too.
    #[tokio::test]
    async fn an_open_is_refused_while_a_hand_off_is_parked() {
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let (_id, _answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let why = facade
            .open(&slot, OpenRequest::default())
            .await
            .expect_err("open is refused while the person owns the screen");
        assert!(why.contains("parked or still finishing on this terminal"), "{why}");
        workspace.close_terminal(&slot);
    }

    /// **A dropped waiter still clears the cached sudo tickets**: the
    /// `ResolveOnDrop` guard resolves the park with Abandoned on the same
    /// path as an answered hand-off.
    #[tokio::test]
    async fn a_dropped_hand_off_clears_the_sudo_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = crate::terminal::test_support::fake_sudo_env(
            dir.path(),
            crate::terminal::test_support::Clear::Normal,
        );
        let (workspace, _rx) = crate::Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        crate::terminal::test_support::wait_for_shell(&entry).await;
        entry.terminal.write_text("sudo true\r").expect("type sudo");
        crate::terminal::test_support::wait_for_log(&log, 1).await;
        crate::terminal::test_support::wait_for_shell(&entry).await;
        let facade = ProdTerminalFacade::from_workspace(&workspace);
        let task = {
            let facade = Arc::clone(&facade);
            let slot = slot.clone();
            let id = entry.id;
            tokio::spawn(async move { facade.hand_off(&slot, id, "the sudo password").await })
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !workspace.terminal_held(&slot) {
            assert!(tokio::time::Instant::now() < deadline, "the hand-off never parked");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        task.abort();
        let _ = task.await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while workspace.terminal_held(&slot) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the abandoned hand-off never resolved"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        assert!(
            text.lines().any(|line| line.starts_with("clear -K ")),
            "the dropped waiter cleared the timestamp: {text}"
        );
        workspace.close_terminal(&slot);
    }
}
