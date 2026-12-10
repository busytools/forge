---
name: forge-board-sweep
description: "Sweeps the board and reports one line: the rows that moved, the waits answered, the epics to close, the next three orchestrator-owned backlog rows. Use when the orchestrator starts a session, when the drive nudges, when the user says status, 'where are we' or 'sweep the board'. Not for a single row's edit (tasks__update)."
---

# forge-board-sweep

Not for a single row's edit (tasks__update).

Board: reads the board.

## Step 1

List the board with tasks__list - the default read carries pending, in-progress, waiting and failed rows.

writes: the working set.

## Step 2

Settle user waits through one door: the board's wait surface.

writes: the answered waits.

## Step 3

Answer `kind: orchestrator` waits, except a hand-over wait (a `kind: orchestrator` wait with no question): leave it waiting; complete the row at the cut's merge, or cancel it with the close's verdict (a completed row with no children and no epic above it is deleted then).

writes: the replies and the row moves.

## Step 4

Close to_close epics.

writes: the closed trees.

## Step 5

Report one line: rows moved, waits answered, hand-over waits held, epics closed, the next three backlog rows.

writes: the sweep line.
