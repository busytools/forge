# The terminal surface

One terminal per seat, in the `forge` server process: the PTY, the screen
model and the scrollback are the server's, the client draws with xterm.js,
and bytes cross the socket as their own binary frames. It is hidden by
default and raised by the strip's **show** or a terminal hand-off's **Open**,
the browser takeover's sibling: the shared hand-off bar at the top, the
terminal under it, and the docked ask deck at the bottom while a hand-off is
parked. The drawing it is held against is
[web-terminal.html](./web-terminal.html), beside this page.

**The raised surface wears the shared hand-off shell.** The bar, the deck and
the dock's card come from `client/src/handoff/` and are shared with the
browser takeover and the document viewer: the **bar** (`HandoffBar`) is the
top row - **back to chat**, the kind mark, the title, the shell and its cwd as
the subtitle while an ask is parked, the state word in its tone, and the
controls; the **deck** (`HandoffAsk`) is the bottom row while an ask is parked
- the agent's reason under the `ask` tag, an optional status line, the note
row with its mic, and the answer row (**Done**, **send feedback** once the
note has words, and **Not now**), a running take's card (a take is one
dictation pass) taking the note field's place; the **card** (`HandoffCard`) is the dock's ask card - the kind
mark, the needs-you tag, the title, the agent's reason, a fixed description of
what Open does beside that reason, its verbs, and a fold control in its head
that collapses the card to one bar. `Terminal.svelte` draws the bar and deck
for the raised surface.

**The terminal belongs to the seat, not the occupant.** It is created lazily
on first use and carries the seat's own cwd and environment - a thread in a
git tree runs in its worktree under the tree it was spawned on, a thread in
a non-git tree in that tree; the orchestrator in the project directory - and `/new`,
`/resume` and a handoff leave the PTY, its shell and its scrollback
untouched. It lives as long as the seat: releasing the seat ends it, and an
explicit `terminal__close`, the shell exiting, an idle close or forge exiting
also ends it. `[terminal] idle_minutes` closes one nobody is attached to, no
hand-off is waiting on, no client holds the keyboard of, and nothing has
called after that long, and the strip's row
goes back to **off**. **A raised surface
belongs to the seat it was opened on**: switching seats lowers it, and the
old terminal keeps running.

**The agent drives it like a human.** There is no agent mode, no wrapper and
no environment flag of its own: the agent types bytes and named keys through
`terminal__write`, runs a command through `terminal__run`, reads the screen
through `terminal__read`, and waits with `terminal__wait` (exact through the
shell's OSC 133 marks, or by the quiet-screen heuristic, which the answer
labels `state.source: heuristic`). The
person's own input is the hand-off's or their own **take control**: while
either holds the terminal the tools are refused, and a hand-off hands the
agent the ending rather than the screen. The keystrokes themselves go from
the client to the server to the PTY master, not into the agent's turn; the
shell may echo them, so a read after the hold resolves can carry what was
typed.

## What it draws

| Region | Shows | Read from |
|---|---|---|
| The hand-off's card | one shared hand-off card: the terminal mark, `terminal hand-off · terminal N`, the agent's reason, the description, **Open terminal**, **Done** and **Not now**. Once the surface is live its live line replaces the description and the actions: `the terminal is open over the window` | the `terminal_hand_off` ask, and the page's own surface state |
| The surface's bar | the shared hand-off bar: **back to chat**, the terminal mark, the title - `terminal N · <shell> · <cwd>` with no ask parked, `terminal hand-off · terminal N` while one is (the bare `terminal hand-off` until the ask names a terminal) - the shell and its cwd as the subtitle under it while an ask is parked, and the state word in its tone: `the agent is running a command`, `waiting for you`, `another client has the keyboard`, `the agent took the keyboard`, `the shell exited`, `the terminal closed`, `you have control`, `view only`, `opening the terminal`, or the server's sentence when it failed or refused a take. The tone is bad for a failure, accent while this client holds control, warn while a hand-off is parked - so `waiting for you` draws warn, and another client's or the agent's hold and an exited shell also draw warn under a parked hand-off - and muted otherwise; the state keeps one fixed-width slot so taking or giving up the keyboard does not reflow the bar. **take control** / **release control** is drawn whenever the surface is live, a parked hand-off included (`taking control...` / `releasing...` while the server answers, disabled until it lands, and the server's refusal in the state line beside the door). **No other door**: back to chat is the close, and the screen is read through the terminal's own accessibility tree | the terminals state push, the record's `terminal`, the page's own surface state and the parked ask |
| The docked ask deck | while a terminal hand-off is parked, docked at the bottom: the agent's reason under the `ask` tag, the note field (`an optional note for the agent`) with the dictation mic and its settings panel, and the answer row - **Done**, **send feedback** once the note has words, and **Not now**. A running take replaces the note field with the shared take card, and the answer row hides while the take runs; while the answer is sending the deck's status line draws `sending...` and the answer row stays hidden; a slow microphone open draws `opening the microphone...` in the deck's line with the answers waiting. A refused answer draws its line above the row and keeps the words and the ask | the `terminal_hand_off` ask, the seat's composer record and the page's own state |
| The surface | the terminal under the bar, filling the rest: the shell's screen, its colours and its cursor | the attach's `terminal_view` repaint, then the kind-4 output frames |
| The strip's row | one pill, like the browser's: the terminal glyph, the state mark, `terminal`, the state in words - `a command is running`, `waiting for you`, `you have control`, `exited`, `idle`, `off` - and a go word: **show** while the terminal is live and lowered, **hide** while this page has the surface up (the raised surface covers the strip row, so **back to chat** in its bar is the door there), and **start** on a seat with no terminal. **The row is the person's door even before an agent opens one.** On a seat with no working tree - the read refused, a thread never spawned, a slot naming no project - the row is a note, not a door: `terminal` and `the seat has no session yet - start it first`, because a terminal opened there would run with no record for the page to draw | the session record's `terminal`, the pushed `terminal_changed` update, and the seat read's refusal for the no-working-tree state |
| The touch key bar | under `pointer: coarse`, while the surface is live: Ctrl and Alt (sticky), Esc, Tab, Ctrl-C, the four arrows, Enter, `/`, `-`, `\|` and `~`, each at a 44px target; it sits below the terminal screen and above the docked ask deck | the page's pointer capability |
| The states | `opening the terminal…`, the server's own sentence when the attach failed, and the terminal when it is live. Every state is words as well as colour | the page's surface state |

## The rules

**The client is a viewer, and xterm.js is the renderer.** The attach answers
with the visible screen as a VT stream - the server's grid, its colours and
its cursor - and every later frame is the shell's own bytes, so the client
sees exactly what the shell wrote. **The attach carries the size the client
fitted to**, so the repaint comes laid out for the client's own grid and is
drawn at once - a repaint for another grid would have to be skipped and asked
for again, which is what read as the screen flushing on a second client.
Frames that land while xterm.js is still loading are
held rather than dropped, up to a 1 MB bound, past which the surface asks for
a fresh repaint instead of drawing a fragment. The DOM renderer is the default;
`@xterm/addon-webgl` is loaded behind a try so a renderer that will not paint
never draws an empty terminal over a live shell. Fit, unicode11, search,
clipboard (OSC 52) and image (Sixel and iTerm2 IIP) are loaded beside it.
**Kitty graphics is not drawn**; that gap is named rather than hidden.

**The keyboard is taken explicitly and lost implicitly.** The person presses
**take control** in the bar, and only then do the key bar and the terminal
take their keys. One holder at a time across clients - another client's take
overrides it - and the agent's own call takes it back from the person.
**Every loss is said**: a client that lost the role reads `another client has
the keyboard` (or `the agent took the keyboard`), so nobody types into a
keyboard they no longer hold. **Going back to chat gives the keyboard up**,
and so does the connection ending; a lower is not something a terminal keeps
the agent out with. **A parked hand-off raises the surface as a viewer**:
take control there to type, and the ending returns the keyboard to the agent.
Outside the role the raised surface is a viewer: the key bar and the
terminal's own input are inert - the touch key bar's Esc closes the deck's
dictation panel while that panel is open, even outside the role, and every
other key stays inert - and the server refuses a keystroke that arrives
anyway, while the output frames keep it live. Inside the role,
Ctrl-C, Ctrl-D, Ctrl-Z and Ctrl-L reach the PTY untouched. **Cmd+J raises and
lowers the surface on the desktop app**, on a seat whose read answers, where
the page handles it; a browser tab keeps that chord for itself, so there the
browser's Back lowers the surface, as the hardware Back does on the phone,
because the surface pushes one history entry. **Cmd+W is the window's on the
desktop and the tab's in a browser**; on the phone's hardware keyboard,
where neither takes it, it lowers the surface. It is never sent to the
shell. **A finger cannot produce Escape, Tab or an arrow**, so the
touch key bar is required rather than a fallback, every control it offers is
44px, and Ctrl and Alt are sticky keys for the next character the soft
keyboard types.

**The deck is the hand-off's answer.** A parked terminal hand-off raises the
shared ask deck at the bottom of the layer, because the dock is behind the
surface while it is up. **The note goes to the agent as a prompt under the
answer**: words in the field are sent as a `prompt_under` (a prompt dispatched
to the session's own chat alongside the answer, before the ending command), so
the session reads them beside the answer - for **Done** and **Not now** alike,
and **send feedback**, which needs words and ends the park as the feedback
ending. A send that never crosses draws `Not sent - the connection
is down.` in the deck's own line, keeps the words in the field and leaves the
ask and the surface up for the retry. **The deck's mic is the composer's
own**: a press starts or ends a take, a hold opens the dictation settings
panel, Escape closes it and returns focus to the note field (or, while a take
card owns the row, to the card's ✕ that abandons the take, else to the deck
itself), the touch key bar's Esc closes the open panel too, and the take's
words land at the end of the field. With the panel closed, Escape reaches the
PTY as before. A running take replaces the field with the shared take card,
and the answer row waits until the card leaves. Every answer lowers the
surface; the shell, its scrollback and its state stay running behind it.

**Accessibility is honest about its limit.** xterm.js's `screenReaderMode`
exposes the buffer as an accessibility tree, so a reader who cannot use a
canvas terminal still gets its content; the bar carries no second copy of the
screen, the same way the browser takeover has none, and both are read through
their own surface. The raised surface is a dialog (`role="dialog"`,
`aria-modal`), its state line is a live region, and every state forge draws
is text as well as colour. A terminal is a grid whose content programs
control, so xterm.js cannot promise WCAG-level semantics for arbitrary curses
output; the states forge draws are the part forge promises. The surface is
not a Tab trap: Tab inside the terminal is the PTY's key, so a trap could not
both leave it to the shell and confine focus, and the bar's controls stay in
the document order instead. Contrast is checked where the token
set is, for the terminal's own chrome; a program chooses its own colours, so
`ls --color` output is not a promise.

**The theme is the client's token set.** The 16 ANSI colours, the cursor and
the selection are tokens in `client/src/theme.ts` beside the rest, so a
second `[client] theme` palette themes the terminal for free. The component
maps those tokens onto xterm's theme, with a fallback hex for each token a
theme does not set and nothing else of its own.

**Every client receives the bytes on its own socket.** The page's connection
decodes kind-4 frames and writes each one to xterm as it lands, on the
desktop, the phone and the web alike - the frames are the shell's own
bytes, so a frame is a write, not a repaint.

**xterm.js is its own chunk.** The surface is imported when a terminal is
first raised, so a session that never opens one never downloads the
renderer. A chunk that will not load lowers the surface instead of leaving
it opening: the strip's row is its door again, and the next show retries.
