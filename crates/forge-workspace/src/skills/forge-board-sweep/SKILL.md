---
name: forge-board-sweep
description: "Sweeps the board and reports one line: the rows that moved, the waits answered, the epics to close, the next three orchestrator-owned backlog rows. Use when the orchestrator starts a session, when the drive nudges, when the user says status, 'where are we' or 'sweep the board'. Not for a single row's edit (tasks__update)."
---

# forge-board-sweep

Not for a single row's edit (tasks__update).

Board: reads the board.

## Step 1

List ready and in-progress rows with tasks__list.

writes: the working set.

## Step 2

Settle user waits through one door: the board's wait surface.

writes: the answered waits.

## Step 3

Answer kind: orchestrator waits.

writes: the replies and the row moves.

## Step 4

Close to_close epics.

writes: the closed trees.

## Step 5

Report one line: rows moved, waits answered, epics closed, the next three backlog rows.

writes: the sweep line.
