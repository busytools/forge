---
name: forge-board-sweep
description: "Sweeps the board and reports one line: the rows that moved, the waits answered, the epics to close, the next three orchestrator-owned backlog rows. Use when the orchestrator starts a session, when the drive nudges, when the user says status, 'where are we' or 'sweep the board'. Threads also use it to advance their own row's waits: a thread holding a look shows the proof in the chat as screenshots or measured evidence (never a document or browser hand-off) and asks the user directly with `AskUserQuestion` (approve or send back), then messages the outcome to its orchestrator; for an orchestrator wait it messages the orchestrator. For a needed-now ask its orchestrator minted on its row and told it to ask, or a user ask past its waiting period whose default initiates the direct ask (or when the drive names an acknowledgement as forgotten), a thread asks the user directly and records the answer with `tasks__answer`. Not for a single row's edit (tasks__update)."
---

# forge-board-sweep

Not for a single row's edit (tasks__update).

Board: reads the board.

## Thread caller

A thread invoking this skill acts only on rows it owns: it advances its own row's waits - for an orchestrator wait it messages its orchestrator; for a look it shows the proof in the chat as screenshots or measured evidence - never a `documents__hand_off` reviewable card or a `browser_hand_off` - and puts the look to the user directly with `AskUserQuestion` (approve or send back), then messages the outcome to its orchestrator; and for a needed-now ask its orchestrator minted on its row and told it to ask, or a user ask past its waiting period whose default initiates the direct ask (or when the drive names an acknowledgement as forgotten), it puts the question to the user directly with `AskUserQuestion`, records the answer on the row itself with `tasks__answer`, and messages its orchestrator the outcome with `agents__send_message`; it never attests a user look, never closes an epic, and never touches another owner's rows. The orchestrator runs the full sweep. Steps 2, 4 and 5 below are the orchestrator's sweep; a thread stops at this rule.

## Step 1

List the board with tasks__list - the default read carries pending, in-progress, waiting and failed rows.

writes: the working set.

## Step 2

Settle every unparked, unsnoozed user wait through one door: the board's wait surface - attest a look the user already gave, withdraw a moot ask with a reason, park a wait the user deferred (stating a fresh waiting period first with `tasks__update` `parked: false` and the new `due`/`default` when the user deferred again), or re-raise a user wait (an ask or a look) with `tasks__raise`. Re-surface every unparked, unsnoozed user ask at each sweep while its waiting period runs: a re-surface is `tasks__raise` on the row, never a report line alone. Give a user ask carrying no `due` one with `tasks__update` (a `due` and a `default`; for a parked ask, state `parked: false` with the new `due`/`default` and park it again). Once a user ask's waiting period has passed (its `due` has run, parked or not, snoozed or not) and the ask is still unanswered, its default runs: `escalate` and `reask` initiate the direct ask, and `expire` ends the row canceled; when the drive names an acknowledgement as forgotten, the direct ask is owed the same way. The seat holding the row puts the question to the user directly with `AskUserQuestion` (the row's question and options) - you when you hold the row, or the holding thread, which records the answer on the row itself with `tasks__answer` and messages you the outcome with `agents__send_message`; you record nothing for an ask on a row a thread holds. A look is the orchestrator's to attest: the seat holding a look shows the proof in the chat as screenshots or measured evidence - never a `documents__hand_off` reviewable card or a `browser_hand_off` - and puts it to the user directly with `AskUserQuestion` (approve or send back). A thread holding a look does so itself in its own chat, then messages the outcome to its orchestrator, which records the user's approve with `tasks__approve` (a send-back updates the row as before); the orchestrator holding a look shows the proof and asks the user directly itself. The orchestrator never re-asks a question a thread is putting or has put to the user. A row whose holding thread is gone - failed or despawned; a sleeping thread is nudged at its next start and is not gone - or an ask on an unowned row - a row with no owner, never a row that was never minted, which `tasks__wait` refuses until taken - is taken by you with `tasks__update` `owner: "orchestrator"` before you ask and record it. Record an answer you asked on the row - `tasks__answer` for an ask, `tasks__approve` for an approve, a send-back: the row's existing detail with the user's words composed onto it, re-sent whole (`tasks__get` first) as the row moves back to in_progress with `tasks__update`, then the owner told to resume with `agents__send_message`. A parked user ask stays exempt only until its `due` passes, never past it; past it, the ask's default runs like any other wait. A parked look stays exempt past its due and never runs a default; an unparked look's due default still runs (`escalate`/`reask` send the orchestrator a message and spend or re-arm the deadline; `expire` cancels the row) but the look never becomes a due-initiated direct ask and keeps its own approve/send-back path; a snoozed look is not named in the drive's nudge and no thread is nudged for it while its snooze holds.

writes: the answered waits.

## Step 3

Advance every unparked dependency or resource wait - move its blocker or blockers or its resource, or say why it stays.

writes: the advanced waits.

## Step 4

Answer `kind: orchestrator` waits, except a hand-over wait (a `kind: orchestrator` wait with no question): leave it waiting; report it held; complete the row at the cut's merge, or cancel it with the close's verdict (a completed row with no children and no epic above it is deleted then).

writes: the replies and the row moves.

## Step 5

Close to_close epics.

writes: the closed trees.

## Step 6

Report one line: rows moved, waits answered, waits advanced, waits re-raised, waits asked directly, hand-over waits held, epics closed, the next three backlog rows.

writes: the sweep line.
