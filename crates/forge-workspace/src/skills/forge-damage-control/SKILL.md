---
name: forge-damage-control
description: "Recovers a session in trouble - a crash, a context overflow, a wedged merge or a lost worktree - without losing the branch or the commits. Use when a build or thread is stuck, when the user says recover, context overflow or wedged, or when a merge will not proceed. Not for a code bug (forge-systematic-debugging), not for a dead server (forge-incident-triage)."
---

# forge-damage-control

Not for a code bug (forge-systematic-debugging), not for a dead server (forge-incident-triage).

Board: the recovery note on the row.

## Step 1

Identify what is intact: the branch, the commits, the worktree, the board row and the transcript. Snapshot before touching anything, and never restore with a destructive checkout or reset before the diff has been read.

writes: the intact inventory.

## Step 2

For a context overflow, write the handoff note before the seat changes: completed work, decisions, in-progress state and the next action, with the board and git history as the ground truth rather than recall.

writes: the handoff note.

## Step 3

For a crash or a state disagreement, reconcile the board, git history and disk: a completed row with no committed output is a disagreement to resolve, not a row to trust. Keep recovered work in a named stash and record what was reconciled.

writes: the reconciliation note.

## Step 4

For a merge, classify each conflict: formatting only or independent additions resolve; competing logic or delete-versus-modify escalates to the user, never a guess. Resolve on a scratch worktree, keep the branch, and verify with a clean conflict scan and the tests.

writes: the resolved branch.

## Step 5

Record what was lost and what was recovered.

writes: the recovery note.
