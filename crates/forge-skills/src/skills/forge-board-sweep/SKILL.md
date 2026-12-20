---
name: forge-board-sweep
description: "Sweeps the board and reports one line: the rows that moved, the waits answered, the epics to close, the next three orchestrator-owned backlog rows. Use when the orchestrator starts a session, when the drive nudges, when the user says status, 'where are we' or 'sweep the board'. Threads also use it to advance their own row's waits by messaging the orchestrator. Not for a single row's edit (tasks__update)."
---

# forge-board-sweep

Not for a single row's edit (tasks__update).

Board: reads the board.

## Thread caller

A thread invoking this skill acts only on rows it owns: it advances its own row's waits by messaging its orchestrator (the orchestrator answers orchestrator and user waits), never attests a user look, never closes an epic, and never touches another owner's rows. The orchestrator runs the full sweep. Steps 2, 4 and 5 below are the orchestrator's sweep; a thread stops at this rule.

## Step 1

List the board with tasks__list - the default read carries pending, in-progress, waiting and failed rows.

writes: the working set.

## Step 2

Settle every unparked, unsnoozed user wait through one door: the board's wait surface - attest a look the user already gave, withdraw a moot ask with a reason, park a wait the user deferred, or re-raise a user wait (an ask or a look) with `tasks__raise`. Re-surface every unparked, unsnoozed user ask at each sweep until it is answered, withdrawn, parked or snoozed: a re-surface is `tasks__raise` on the row, never a report line alone. When a user wait's deadline default has run (escalate or reask), or an acknowledgement was forgotten, put the question to the user directly with `AskUserQuestion` (the row's question and options; for a look, approve or send back); record the answer on the row - `tasks__answer` for an ask, `tasks__approve` for an approve, a send-back: the user's words appended to the row's detail and the row moved back to in_progress with `tasks__update`, then the owner told to resume with `agents__send_message`.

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

Report one line: rows moved, waits answered, waits advanced, waits re-raised, hand-over waits held, epics closed, the next three backlog rows.

writes: the sweep line.
