# Board

One project's board, opened as a takeover at
`/board/{org}/{project}`. It opens on the **window**: what needs the
reader, what is moving, what is stuck, and what is next, with the backlog
folded below, in that order. The **full board** of lanes and the **archive** of closed rows are
one toggle away on the same page, never the front door. The fleet stays the
glance; this is the world, and nothing of any other project appears here.
The drawing it is held against is [web-board.html](./web-board.html),
beside this page.

It is reached from two doors: `open board` on the project's row on the
[home](./home.md), and the tasks strip in a session's chat, which carries
`open board` first in its list. Both open the same page. `back` and `done`
return the reader where they came from, and a deep link with nothing to go
back to lands on the home.

The page draws from the `board` subject: a project's rows, schedules and
connector sets ride in that subject's record, and the server patches the
record when they move. So a seat that claims a row, a row that is cut, or a
move made in another view arrives as a patch, and the page redraws without
the reader doing anything. **A patch carries only the rows whose facts
moved**: a row's ages are the page's own clock, so a re-encode that only
advanced them sends nothing, and the row keeps ticking from the write that
last carried it. The record carries only the window's fields: a
row's worked time, its ages, whether its owner is live, its marks, its wait,
its rollup, its epic's subject and its `blocks` (the ids of the live rows
waiting directly on it, sorted). The row's `detail` brief and its transition
history are **not** in that read - they load on demand through the
`task_detail` command when a drawer opens, and come back as a `task_detail`
update for that one row - so a board read is bounded by its row count rather
than by how much each row has accumulated. The closed view is its own
subject, `archived`, read once each time the toggle opens. The seat chips and
the fleet's `waiting on you` count come from the home snapshot beside it; the
row and running counts are the board's own.

**There is no beat.** A row's ages and time-derived marks are computed at
draw time from the row's own timestamps and the landing of the write that
carried it (`client/src/board/clock.ts`), so a watched board ticks every five seconds
without a read: the `wrote ... ago` line, the card's worked time, and every
wait age move together from the same anchored figure. A page nobody is watching asks
nothing, and a return asks nothing either: one socket connection carries every
subscription as a stream, so the record and its frames kept arriving while the
page was away, and the return draws them.

The header has its own rhythm: the breadcrumb (`back` and the project's
name) shares one line and one baseline with the seat chips and `done`, the
counts (`N waiting on you`, `N rows`, `N running`) are a quiet line of their
own under it, and the window/full board/archived tabs sit below with clear
space between. **A capped read says so**: the server carries at most 100 of
a project's live rows, waiting and running work first, and a page drawing
fewer than the project holds reads `N of M rows` rather than understating
the board.

The page hears the updates that move what it draws: a task write, a
schedule set, a connector set, a drawer's row, and the seat events a row's
liveness is read from. **A task write is applied from its frame, with no
read**: the `tasks_changed` frame carries the project's live set, and the
derived facts are recomputed at draw time, so the frame and the page's own
tick keep them current together.

## The window

Ordered by what a reader acts on: a reader of a fleet does not want one
card per agent, they want what needs them, what is moving, what is stuck,
what is next, and what is waiting in the queue. The window is five regions
in that order - needs you, in flight, blocked, next, and the backlog folded
below them - each under its heading and count.

**The facts a retired exception list used to carry still draw, on the rows
they are about**: an owner with no session behind it is named `gone` on
its line, a completion's evidence verdict rides the need card that asks for
it, and a live thread holding no row is the home fleet's own miss.

**A row's front carries only what a person acts on**: a short title, the
owner, and how long since it moved - plus the one reason it waits, when it
is blocked. The why, the links, the evidence and the history live in the
row's own page, which a press opens (`task_detail`). Nothing is dropped:
the front is the sentence, the page is the paragraph.

**A long subject draws its first clause.** Subjects are short by
convention - `tasks__create` states it: one line, the what, with the why
in `detail` - but a row written before that convention keeps its whole
text. The window draws its first clause, cut at the sentence or a spaced
hyphen, and the full subject rides the line: it is the row's own words,
never a title composed for it, and the row's page reads it whole.

### Needs you

The rows waiting on the reader, as cards - looks first, because a look is a
row nobody can close until it is given, then every ask by its
wait's own age whichever kind it is. **A row waiting on the reader is
blocked on them**, not annotated: the wait is the row's blocker, and the
row lands here first - the orchestrator mints every ask on the person
except a thread's four direct cases as a board row with its waiting
period. A needed-now ask is put to the reader directly at once by the row's
owner; the card stays until the answer is recorded. An ask that is not
immediate waits out its period here. A thread's four direct cases are
asked directly in the thread's own chat: a look's row still shows here as a
card because it waits on the reader's approval, while the other three never
appear as a card.

**A card is an ask, not a dossier**: it reads as an ask at a glance, and
the detail sits behind its own small controls. Every card is one quiet meta
line - the kind, the row's subject and owner, how long the wait has run
(counted from the wait's own start, never from the row's last edit), and
its lifecycle chips - then the question, then what the reader does about
it.

There are five kinds, and the ask's kind decides the value the answer
carries:

| Kind | The ask | The bar |
|---|---|---|
| a look | `Approve <artifact> or say what to change` | `approve` (filled), `send back` (outlined), the send-back words behind `add a note` |
| decision | the question, with the options the orchestrator enumerated | the options as filled pills, answered with one press; the note optional |
| clarification | a question whose answer is the reader's own words | `answer in your words` opens the box, `answer` sends it as text |
| exception | something the run could not settle | `retry`, `rescope`, `drop`, `diagnose` as filled presses, one disposition |
| teaching | a recurring trouble and the class it belongs to | `write the lesson` opens the box, `settle the class` sends the words as the answer and the lesson |

**Every word box on the board carries the composer's own dictation**: the
send-back field, the answer box, the lesson box and the note all wear the mic,
a take draws its bar in the field's place while it runs, and its words land
back in the box that began them - one take per page, the same rule the
composer and the review page keep.

A **teaching's** answer writes a project policy note for its class: the
project's orchestrator reads it from its next spawn (a resumed orchestrator sees it after
its next spawn or its own `tasks__policy` read), and the drive stops
raising that class. A **look card** also draws two of the core's refusals
rather than offering the press: a root whose children are still open cannot
close on a look and draws the count in place of `approve`, and a look with
no verified evidence behind its completion draws that hold; `send back`
stays either way.

**Every card carries its lifecycle in words, and the words are the
person's.** A deadline chip names the default that runs if the ask is
ignored and when - `escalate at 14:02`, `expire at 14:02`, `reask at
14:02`; never approve. Every ask and look is minted with one; a
status-only revive of a wait whose deadline was spent clears it, so that
card carries none until a timer is stated. An ask the
reader has seen says `seen` in the meta line, and one that stood unanswered
past the drive's reminder says `seen, forgotten`; one they deferred says
`snoozed`; all keep their card, because hiding it would be the board
deciding for the person. The footer is one row of small quiet controls:
`discuss` and `open the row` stay the quietest, `mark seen` is the ghost of
the pair and turns into a pressed `seen` pill with a tick once pressed, and
`snooze` is one control whose picker opens the shared bottom sheet (described
under [The pickers](#the-pickers)) headed `snooze` with `1h` and `until it
moves`; its trigger reads `snooze` while the card is not snoozed, and while
it is snoozed it reads the chosen deferral's own label while this page still
holds that choice for the card, or `snoozed` otherwise. A choice is cleared
when the card leaves the window's needs list, or when a confirmed snooze is
drawn unsnoozed; so a reloaded card, a deferral the page recorded no choice
for, or one arriving after this page's own snooze ended reads `snoozed`. A
card carries only whether it is snoozed, not which deferral. That word
matches no option, so no option row is marked current and the sheet opens
on its first option row.
Acknowledging and snoozing are the reader's own acts: no agent has a verb for
either, so the press that writes them is always the person's.

**`discuss` notifies the owner seat and opens it.** The door draws only on a
window need card whose owner has a live seat - an unowned row and a row whose
owner's session is gone draw none, and the full board's waiting-on-you strip
carries no `discuss` door. A plain press sends that seat one prompt naming
the row - `I want to discuss this row: <subject> (row <id>). Read the row
and start the conversation.`, where `<subject>` is the row's trimmed subject
and `<id>` its full task id - as the person's own send: the seat's page
opens and shows the prompt as their message, and the agent reads the row and
starts the conversation. The prompt joins [the queue pile](./queue.md) on
the seat's page at the press, so it draws as `sending` until the core takes
it; a refusal by the core draws the not-sent line there with its retry. A
modified or non-primary click is left to the browser - the app sends
nothing and does not prevent the click - and when the socket is closed the
press stays on the board and the card says `the socket is closed, so the
agent was not notified`.

Where a card carries evidence, it is one summary line: the gate's own word
(`evidence verified`, `evidence unchecked`, `evidence refused`) and either
the bounded excerpt, which `more` expands and `less` folds back, or - when
the project's orchestrator vouched for an artifact the gate cannot check
mechanically, like one outside git - `orchestrator-verified:` followed by the
orchestrator's own words. The marker is chrome drawn only from the row's
`orchestrator_verified` field, never composed into or out of the excerpt, so an
excerpt that spells the marker proves nothing. The full line always rides
the title. The expander is drawn when the drawn line is actually clipped at
the card's width or when an excerpt is folded behind it, and it stays drawn
while expanded so `less` is reachable; a line that fits with nothing behind
it carries no control. When a row carries both, the quote is the line and
the excerpt draws on its own line under it once expanded, rather than being
dropped. A claim with no excerpt still states its word.

**One action bar per card, and the hierarchy is by shape.** The primary
actions - `approve` on a look, the option pills on a decision, a
disposition on an exception, `answer` and `settle the class` on the kinds
whose value is words - are the only filled controls; `send back` is
outlined at the same height and radius; the note is a ghost button, a
button rather than an underline. The row's own doors are not actions: they
sit in a hairline-separated footer as content-sized pills at a full pill
radius, one 8px gap, folding onto a second row on a narrow card rather than
splitting a label - `discuss`, `open the row`, `mark seen` (or the pressed
`seen`), and the `snooze` control.

### In flight

One line per row a seat is holding: the short title, the owner, and how
long since the row moved. The owner's label is a door into that seat's
session when the project holds it, and an owner with no session behind it
reads `<owner> gone` rather than passing as held. The line is the whole
front: the row's running words, what it last touched and the measure it is
next judged by are the row's page's, one press away.

### Blocked

The rows waiting on something that is not the reader: another row, a
resource, or the orchestrator's answer. Each line names what it waits on
and, where the wait is a row this board holds, who holds that row - the
seat who clears it - as `waiting on <row> (<owner>)`, with the owner in
parentheses only when the blocker has one (an unowned blocker draws
`waiting on <row>`). A dependency wait names every blocker as
`waiting on <row> (<owner>), ...`, in the row's sorted blocker order; a
single blocker keeps `waiting on <row> (<owner>)`. A blocker the board
does not carry falls back to its id, an empty set to `another row`. The
wait wraps rather than clipping, and at 430 it drops to its own line under
the title and age. The wait's own age rides the line, counted from the
wait's start, never the row's last edit. Zero is the goal, and an empty
region says so rather than disappearing.

A row waiting on the reader is not here: it is a card under needs you,
because the ask is the reader's to answer.

### Next

The ranked ready queue: the ready and unowned rows in the order the orchestrator
would dispatch them (rank, then creation), each with its estimate - or its
cadence, marked `standing`, for work that never finishes. The line's right
edge carries the row's rank in the queue, so the order is read as one.

### The backlog

Everything pending that is not in the ready queue, folded away: the heading
counts it and the fold (`show the rows (N)`) unfolds it, reading `show
less` while open. Folded, the region draws the fold and the groups it
holds, one chip per group with its count; opened, it draws each group's
heading and one line per row - the short title and how long since it moved,
never the dossier.

**A group is the epic a row belongs under**, by the epic's own subject;
rows with no epic share the `no epic` group, and an epic whose own
children have moved on keeps its group rather than sliding into `no epic`.
A group whose epic is not in the drawn rows (one the server's row cap left
out, or one that ended while its child stayed open) is named from the
`parent_subject` the server sends on the child. The groups are ordered by
size and the rows inside each by the queue's order, so the backlog reads
as the shape it has rather than as an endless list. The rows are the
pending set the board holds; a row the server capped out of its read is
not counted here, and the header's `N of M rows` is what says so.

## The full board

The lanes face, under the `full board` toggle.

| Region | Shows | Read from |
|---|---|---|
| Top bar | `back` and the project's name on the breadcrumb line with the seat chips and `done`, and the counts (`N waiting on you`, `N rows`, `N running`) as their own quiet line under it | the route and the snapshot |
| The switch | `window`, `full board`, `archived` | the page's own state |
| Waiting on you | the rows whose wait is on the person - a look, or one of the four asks - each card leading with the wait's ask, with the row's links and a look's artifact beside it; the verify gate (`approve`, a words box, `send back`), or the ask's own door: the option pills, a free-text answer, the four disposals, or the lesson box; a root whose children are not all done draws the count and the send-back instead of `approve` | `waiting_on`, the request's kind and options, the row's anchored wait age, the row's links, and the row's `rollup` |
| Lanes | every LIVE card, in its state's lane, with the Backlog folded to its ten | the board's `projects[].rows` |
| Create | a subject box, an epic picker (`the epic` sheet, described under [The pickers](#the-pickers)) and `+ add`, which files the row at the queue's end | `task_create` |

Three lanes, drawn in this order: **Backlog** (pending), **Waiting**,
**In progress**. A terminal row leaves the bulk board the moment it ends -
its state, when it was archived and its `restore` are the `archived`
toggle's - so no Completed, Failed or Canceled lane is drawn here. The pool
of everything not yet started leads, then the lane that wants the reader,
then the work. Backlog is the `pending` status: work kept to look at later,
not by itself an assignment and not a promise to start. A lane is a name,
its count and a rule, with its cards under it - no box around the column -
and the lanes wrap to a second row rather than scroll sideways.

**The Backlog folds.** A queue accumulates for the life of the work, so the
Backlog draws its top ten and the rest waits behind a `show all (N)` control
under the last card. A card the reader is dropping into the folded lane
stays drawn while the core's answer is in flight, and a jump aimed at a
folded row opens the fold and lands on it. Waiting and In progress never
fold.

### A card

Three lines, top to bottom:

- the mark, then the subject. A row in progress displays its `active_form`
  where it has one, with the subject under it.
- the owner (their initial in a disc, linking to their session page, or
  `unclaimed`), the epic it belongs under where it has one, its links, and
  its chips - with a `done/total` rollup beside them on a parent.
- worked time against the estimate with the measure under it, and how long
  since the row last moved (`wrote 12s ago`, breathing while the row is
  running and recently wrote).

**The tree reads in two marks.** A parent's card wears an `epic` pill and a
solid left spine; each child wears the epic's name in a pill with a return
arrow and a dimmer spine. The child's card pill is a door: it brings the
epic's own card into view and flashes it.

The mark carries shape as well as colour, so the board reads without colour.
The live lanes draw the first three; the archived shelf draws the finished
three beside the same row's state word:

| Status | Mark | The state |
|---|---|---|
| Pending | a ring | queued, not started |
| In progress | a filled accent dot | a seat is on it |
| Waiting | a warning square | a wait, a question or the verify gate |
| Completed | a tick | done |
| Failed | a cross | it ended in failure |
| Canceled | a dim bar | withdrawn, kept for the record |

The chips, in words. The five marks, the evidence verdict and `blocks` (the
ids of the live rows waiting directly on this row, sorted) are the server's
own derivation; the wait's kind and its age, `owner gone` and
`reserved for you` are read here from the row's fields:

| Chip | Tone | Means |
|---|---|---|
| `waiting on you` | warn | an ask on the person, or a look park on a row minted `verify: user` |
| `on <row>` | warn | waiting on another row's completion |
| `on N rows` | warn | waiting on more than one row: the dependency wait's blockers, drawn as a count |
| `waiting on a resource` | warn | waiting on something outside the board |
| `waiting on the orchestrator` | warn | a thread's block on its orchestrator's answer, or a hand-over held to the cut's merge or close |
| `waiting <3h>` | bad | the wait's own age has passed the window |
| `overdue` | bad | worked time has crossed the estimate |
| `no change <5h` | dim | untouched past the band, and its owner is still live |
| `owner gone` | bad | its owner is no longer a live seat |
| `blocks N` | blue | how many live rows wait directly on this one, drawn only when N > 0; the rows are listed in the row page's Blocks section as doors, with an id only for a row the board does not carry |
| `in review` | blue | an unmerged pull-request link on a live row |
| `to close` | blue | a root whose children are all done, waiting for its close |
| `reserved for you` | dim | the user reserved this pick: the drive leaves it, it never reads ready, and no claim takes it |

A terminal row carries no chips: what it ended as, and the orchestrator's
attestation where one was recorded, are read on the archived shelf.

**The look has two doors, and the row page draws both.** The user's own
`approve` sits on the window's look card and on the strip; the orchestrator
completes the row through `tasks__approve` with the approval quoted - from the
chat when it asked the look itself, or from the holding thread's reported
outcome - which records the approval on the row. The row then
ends, so its archived shelf line says `orchestrator attested`, and its row page -
opened from that line - draws the quote with a `reopen` button: reopening
strikes the attestation and parks the row on the user again. The page's
`pick` line is the other side of the drive: `reserve for you` marks the row
so the drive never dispatches it, and `release` takes that back.

**A wait leads with its ask.** The row page opens on an orchestrator wait's
`question` where it carries one; a look on
`Approve <artifact> or say what to change` (the first PR or path link whose
target is an http(s) URL, by its label or the target's last path segment,
else the row's subject, else `this row` - the same sentence the window card
leads with); an ask on the user on its request's `question`; else the
wait's own `detail`, else the row's `detail`, else the row's subject for a
wait on the user; a dependency, resource or orchestrator wait with none of
those falls back to the state sentence the next paragraph gives. On the
row page an ask on the user that would only repeat the header subject is
dropped from the ask block and the state sentence draws instead; the
waiting strip keeps the subject as its ask and hides the subject line
under it. For a wait on the user the row's `detail` brief sits under the
ask it belongs to; a non-user waiting row keeps its brief above the wait
section. When the row's `detail` is itself the ask, it is drawn once as
the ask and no separate brief appears.
An `orchestrator` wait is not the person's to answer, so it stays out of the
waiting strip and draws no card there, while its lane card draws
`waiting on the orchestrator`. One carrying a `question` is a thread's block
on its orchestrator's answer, and the row page says `Waiting on the
orchestrator's answer.` A questionless one is the hand-over shape, custody
of the cut held to its merge or close, and the row page says `Handed over to
the orchestrator, waiting on the cut to land.` A dependency wait says
`Waiting on <id>.` for one blocker, `Waiting on N tasks.` for more than
one, and `Waiting on another row.` for an empty blocker set (a wait
stored before the blocker-set shape; new writes refuse it). A resource
wait says `Waiting on a resource.` A wait on the user says
`A decision is waiting on you.`; a clarification, exception or teaching
says `A question is waiting on your answer.`, `A fault is waiting on
your disposition.` or `A recurring trouble is waiting on your lesson.`,
and a look says `This row is finished and waits on your approval.`

**A dependency wait names its blockers as doors.** Every blocker is a door
in the drawer's own row grammar - `State · subject`, the owner at the
right, an arrow to the blocker's row - drawn under the wait in a column of
their own; a blocker the board does not carry, or one that has ended, draws
its id as plain text with no jump. When the wait names more than one
blocker, a note under the wait says how many must end: `both must end
before this row is released` for two, `all three must end before this row
is released` for three, and `all N must end before this row is released`
for four or more. A row is released when its wait is cleared and it
returns to pending (not the pick's `release` action). A single blocker
draws the same list with one door and no note. A **Blocks** section below
the wait lists the live rows waiting directly on this row as the same
doors, drawn only when it blocks at least one row and never for an empty
list.

In a look the
artifact is its own door, `look at <name>`, in the same pill grammar as
`approve` and `send back`; when the artifact is already one of the row's
references, the door is its only showing and the links line keeps the others.

The links come off the row's own list: a URL follows in a new tab under its
label, and a path or a branch draws as text rather than a dead anchor.

## The pickers

The board draws all three of its choices through the shared `Picker`
(`client/src/components/Picker.svelte`), never a native `<select>`: the
owner trigger on every lane card of the full board, the epic picker on the
create line, and the snooze pill in a need card's footer. The component is
shared with the share sheet's seat picker ([the share sheet](./share.md)),
which uses it as the boxed `field` variant: a visible uppercase label beside
a boxed trigger. The board keeps the compact triggers instead: `inline` for
the owner and epic triggers, which read as inline mono text (12.5px,
`--dim`, a 12px chevron, no visible label), and `pill` for the snooze
trigger, the 24px pill (`--s3` fill and `--text` when the card is snoozed).
The readable sentence is the trigger's `aria-label` - `the seat holding
<subject>`, `the epic it belongs under`, `snooze this ask` - never a visible
uppercase label.

The open surface is the shared bottom sheet: a 62% veil over the board, the
grab bar at the top of the sheet, a short uppercase heading (`the owner`,
`the epic`, `snooze`), 48px option rows with the current option row filled
`--sel` and ticked `--accent`, and `cancel`. It opens focused on the current
option row when one matches, else the first option row (an unsnoozed or
reloaded-snoozed card, or an owner or epic value absent from its options).
It takes a history entry so
the hardware Back closes it, keeps Tab inside the sheet, and returns focus
to the trigger; choosing an option row closes the sheet, as do Escape, a
veil tap, `cancel` and the hardware Back. Choosing an owner dispatches
`task_assign`; choosing an epic sets the create line's parent, which `+ add`
sends with `task_create`; choosing a deferral dispatches `task_snooze`.

Compact triggers take a 44px target under `@media (pointer: coarse)`; the
sheet's option rows are 48px and its cancel 44px. The desktop app, the
Android app and the web client all draw this one page and the same sheet.

## The archive

The `archived` toggle reads the closed view and is where finished work
lives: the terminal rows still in the live set, then the archive, each with
its state mark and word, `orchestrator attested` where the orchestrator recorded one, when
it was archived (a row closed but not yet archived says so), and a `restore`
that brings the row and the tree it took back to the live set. The row's
subject is a door: it opens the row page whole, which is where a completed
row's brief, history, attestation quote and `reopen` are read. The read
happens once per opening; a task write while it is open is not applied to
it, because the closed set is history and the opening is the reader's own
ask.

## Moving a card

The drag is the full board's interaction, and what the card lands on decides
the command: another lane is a move carrying its place (`task_move`), a
position inside its own lane is a re-rank by drop position (`task_rank`), and
a seat chip is an assignment (`task_assign`). A lane's whole column takes the
drop, an empty one included, and the place the drop chose is the priority the
row keeps on either path. A drop into the Waiting lane states no wait by
itself: a row minted `verify: user` holding no wait lands parked on the user's
look, any other row is refused, because a waiting row holds a wait and the
wait is stated with `tasks__wait`, and a row that still holds its wait keeps
it - the drop revives that wait, never the look. A press that never passes six
pixels is a click,
which opens the row's own page. A dropped card lands where it was put at once
and the wire's own snapshot reconciles it a moment later; it animates into
place unless the reader has asked for reduced motion.

The keyboard has the same power without a row of buttons: the arrow keys on
a focused card re-order it within its lane, and the owner picker on the card
is a control like any other.

## The row's page

A click - or Enter or Space on a focused card, or `open the row` on a window
card - opens the row over the board. The drawer asks for the row whole
(`task_detail`) as it opens, so its `detail` brief and its history - which
the board's own read leaves out - arrive a moment later and draw where they
belong: its fields (state, owner, estimate, worked, both clocks, its parent,
its `pick` line and its links), **Its tasks** on a parent, **What it waits
on** (or **Waiting on you** when the wait is on the person) with its blocker
doors and, on a multi-blocker dependency wait, the note that every blocker
must end, the strip's own controls, its **Blocks** when live rows wait on
it, its **History** (the row's own transitions, the newest twenty,
with `showing the last N of M` when the tail is capped), and the way into
the owner's session. The button, the scrim and Escape all close it, and the
card has the keyboard back when it goes.

**Every control is one command on the socket, carrying this project on it.**
`task_move` moves a row between lanes and lands it at the drop's place,
`task_rank` re-orders it, `task_assign` changes its owner, `task_verdict`
approves or sends back a verify row, and `task_answer` answers an ask with
the value its kind needs - `choice` for a decision, `text` for a
clarification or a teaching, `disposition` for an exception - with the
note in `words` and a teaching's policy note in `lesson`. `task_ack` marks
an ask seen, `task_snooze` defers it (`until` a span such as `1h`, or
`activity`), and `board_seen` stamps the last look as the reader leaves
the window. `task_create` files a row, `task_reopen` strikes an orchestrator's
attestation, `task_reserve` reserves or releases the pick, `task_restore`
brings a closed row back, and `task_detail` asks for one row whole. A
refused edit says so on the service line rather than silently reverting.

## The states the page can be in

- **A window**, the ordinary case.
- **Before the first frame**: a route can be addressed before the snapshot
  lands; the page says it is reading, and a subscription the server turns
  down says so in its own words instead of reading forever.
- **Unknown**: a project the snapshot does not carry draws its name and one
  line saying this forge does not hold it, with no regions or lanes, and no
  create line - a row filed there would name a project `forge.toml` has no
  entry for.
- **Empty**: a project with no live rows draws the window's all-clear as a
  claim with its evidence - when the board was checked - and its five
  regions say what they hold none of; the full
  board draws its three empty lanes and the create line. A payload from a
  server older than the attention fields says `nothing is waiting on you`
  plainly rather than inventing evidence.
- **A capped read**: a project whose live rows exceed the server's 100-row
  window draws what it holds and says `N of M rows` in the header, never a
  plain count that reads as the whole project.
- **The archive reading, refused, or empty**: the toggle says which.
- **A set of seats**: the seat chips draw only when the project holds one; a
  project with nothing running draws none.
- **Catching up**: a version gap keeps the record on screen and draws a
  `catching up` phrase in the header while one whole read lands, so the
  figures are never silently stale.
- **Held updates**: a frame this client cannot place is counted as `N held`
  in the header, never dropped (rule 25).
- **A record this client could not read**: the page says so in the fleet's
  place rather than drawing an empty board, which would read as a project
  with no rows.

## Motion

A card arrives, moves and leaves as a move rather than a pop: a new ask
flies in, a card re-ordered or answered slides to its new place, and a
resolved card fades out. A reader whose system asks for reduced motion gets
the position change with no animation. The same motion runs on the desktop
app, the web client and Android, which draw this one page.

## The two widths

Checked at **1600** and at **430**, against the drawing beside it. The window's
need cards are a grid of `minmax(330px, 1fr)` columns, so 1600 sets four
371px asks side by side (373 with an overlay scrollbar), a medium window sets
two, and a phone stacks them;
the lanes are `minmax(260px, 1fr)` columns, so a phone stacks them too, and
neither scrolls sideways. A phone's top bar keeps the count that asks something of the reader
and drops the row totals. **A line row is one line at both widths**, with one
exception: a blocked row's wait never clips. On a phone it drops to a second
line, and wherever the words do not fit it wraps rather than ellipsizing,
because the seat that clears the wait sits at their end and an ellipsis there
would cut the fact the row exists to name. Elsewhere at 430 the title
ellipsizes and its owner and age keep their cells, so a row never wraps into
the paragraph it replaced. Every control on the window takes
a 44px target under `@media (pointer: coarse)` - the full board's owner link
and reference links are the pre-existing exception, and nothing here claims
them - and the drag is a pointer gesture, so it is the same one under a
finger. The board's pickers follow the same coarse-pointer rule (44px
targets), and the sheet holds a min(78% of the viewport, 640px) cap with its
rows scrolling inside it.