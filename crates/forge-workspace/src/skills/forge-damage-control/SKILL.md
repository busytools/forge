---
name: forge-damage-control
description: "Recovers a session in trouble - a crash, a context overflow, a wedged merge or a lost worktree - without losing the branch or the commits. Use when a build or thread is stuck, when the user says recover, context overflow or wedged, or when a merge will not proceed. Not for a code bug (forge-systematic-debugging), not for a dead server (forge-incident-triage)."
---

# forge-damage-control

Not for a code bug (forge-systematic-debugging), not for a dead server (forge-incident-triage).

Board: the recovery note on the row.

## Step 1

Identify what is intact: the branch, the commits, the worktree, the transcript.

writes: the intact inventory.

## Step 2

For a context overflow, write the handoff note before the seat changes.

writes: the handoff note.

## Step 3

For a merge, resolve on a scratch worktree and keep the branch.

writes: the resolved branch.

## Step 4

Record what was lost and what was recovered.

writes: the recovery note.
