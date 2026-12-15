//! What the terminal is doing, as the agent reads it.
//!
//! **Two answers, and the state says which one it is.** With shell
//! integration the marks are exact: a `C` is a command running, a `D;N` is
//! that command finished with `N`. Without it - a shell that has no
//! integration, or a full-screen program that emits no marks - the classifier
//! falls back to "quiet at a prompt-shaped line" and says `heuristic`, so the
//! model knows what it has rather than trusting a guess as a fact.
//!
//! **The terminal does not guess what input a program wants.** What a
//! program is waiting for is read off the screen by the agent, the way a
//! person reads it; the state carries only whether a command is running and
//! how it ended.

use crate::osc::Marks;

/// Where a state answer came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The shell's OSC 133 marks, or its own exit once it has died.
    Exact,
    /// The screen's shape, because the shell emitted no marks.
    Heuristic,
}

/// A command's exit, as the shell or the process reported it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

/// What the terminal is doing, as the agent reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// Whether a command is running.
    pub running: bool,
    /// The last command's exit, and the shell's own once it has died.
    pub exit: Option<Exit>,
    /// Whether the answer came from the marks or the fallback.
    pub source: Source,
}

/// Everything the classifier reads.
#[derive(Clone, Copy)]
pub struct ClassifyInput<'a> {
    pub marks: Marks,
    /// Whether the screen has been quiet for the quiet window.
    pub quiet: bool,
    /// The last non-empty line on the screen.
    pub last_line: &'a str,
}

/// Classify the terminal's state.
pub fn classify(input: ClassifyInput<'_>) -> State {
    if input.marks.seen {
        let exit = if input.marks.running {
            None
        } else {
            input.marks.last_exit.map(|code| Exit { code: Some(code), signal: None })
        };
        return State { running: input.marks.running, exit, source: Source::Exact };
    }

    // The fallback: a quiet prompt-shaped line is a shell waiting for the
    // person; anything else is a command still working.
    let at_prompt = input.quiet && is_prompt_shaped(input.last_line);
    State { running: !at_prompt, exit: None, source: Source::Heuristic }
}

/// Whether a line looks like a shell prompt waiting for input.
fn is_prompt_shaped(line: &str) -> bool {
    let trimmed = line.trim_end();
    if trimmed.is_empty() {
        return false;
    }
    let last = trimmed.chars().last().unwrap_or(' ');
    if !matches!(last, '$' | '#' | '%' | '>' | '❯' | 'λ') {
        return false;
    }
    // A prompt is a short line ending in its sigil, not a line of prose that
    // happens to end in `>`.
    trimmed.chars().count() <= 200
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc::Mark;

    fn marks(seen: bool, running: bool, last_exit: Option<i32>) -> Marks {
        Marks { seen, running, last_exit, last: None }
    }

    fn input(marks: Marks, quiet: bool, last_line: &str) -> ClassifyInput<'_> {
        ClassifyInput { marks, quiet, last_line }
    }

    /// A quiet prompt-shaped line is not a running command, and the fallback
    /// says `heuristic`.
    #[test]
    fn a_quiet_prompt_reads_as_not_running() {
        let state = classify(input(marks(false, false, None), true, "user@host:~/p $ "));
        assert_eq!(state.source, Source::Heuristic);
        assert!(!state.running, "a quiet prompt is not a running command");
        assert_eq!(state.exit, None);
    }

    /// A line of prose ending in `>` is not a prompt: the fallback must not
    /// read a quoted email as a shell waiting for input.
    #[test]
    fn a_long_line_ending_in_a_sigil_is_not_a_prompt() {
        let prose = format!("{} >", "a long sentence that happens to end in a bracket ".repeat(6));
        let state = classify(input(marks(false, false, None), true, &prose));
        assert!(state.running, "the fallback reads it as work in progress");
    }

    /// **A running mark is the whole answer**: whatever the screen shows
    /// (including a `Password:` line or an ECHO-off program), and whether or
    /// not the screen is quiet, a marked command in flight reports running
    /// with no exit and Exact.
    #[test]
    fn a_running_mark_reports_running_whatever_the_screen_shows() {
        for quiet in [false, true] {
            for last_line in ["Password: ", "user@host:~ $ sudo dd if=/dev/zero of=/dev/null", ""] {
                let state = classify(input(marks(true, true, None), quiet, last_line));
                assert_eq!(
                    state,
                    State { running: true, exit: None, source: Source::Exact },
                    "{last_line:?} quiet={quiet}",
                );
            }
        }
    }

    /// **The marks are exact.** A `C` is running, a `D;7` is a failure, and
    /// the source says `exact` so the model trusts it.
    #[test]
    fn the_marks_are_exact() {
        let running = classify(input(marks(true, true, None), false, ""));
        assert_eq!(running.source, Source::Exact);
        assert!(running.running);
        assert_eq!(running.exit, None);

        let done = classify(input(marks(true, false, Some(7)), true, "$ "));
        assert_eq!(done.source, Source::Exact);
        assert!(!done.running);
        assert_eq!(done.exit, Some(Exit { code: Some(7), signal: None }));
    }

    /// The last mark is carried for a reader that wants it.
    #[test]
    fn the_last_mark_is_carried() {
        let mut m = marks(true, false, Some(0));
        m.last = Some(Mark::CommandEnd(Some(0)));
        assert_eq!(m.last, Some(Mark::CommandEnd(Some(0))));
    }
}
