---
name: forge-thread-lifecycle
description: "Opens, kicks, winds down and despawns a thread - the clean handshake and the label rule. Use when the orchestrator dispatches a cut, when a thread finishes or is abandoned, or when the user says spawn, wind down or despawn. Not for doing the work (forge-thread), not for the board sweep (forge-board-sweep)."
---

# forge-thread-lifecycle

Not for doing the work (forge-thread), not for the board sweep (forge-board-sweep).

Board: the owner and the close.

## Step 1

Choose a task-specific label.

writes: the label.

## Step 2

Open with agents__spawn(label, charter, kick, interactive), passing `interactive: true` unless the thread never talks to the user (a pure sweep or measurement), and naming that exception in the charter. After a despawn that kept `worktree-<label>` (a `branch_cleanup_warning`), open without `kick`, run the kept-branch reset and check in `agents__spawn` before the new session commits, then send the kick naming the old tip.

writes: the thread row and the kick (after the kept-branch check when one applies).

## Step 3

Confirm pickup from agents__list and the claimed row.

writes: the pickup line on the row.

## Step 4

Wind down with the handshake: finish the step, hand off anything in flight, commit what is in flight, leave its worktree clean, name any branch commits it must keep, then ping.

writes: the thread's confirm.

## Step 5

Despawn with agents__despawn, only once the purpose it was spawned for is finished (or the user ends it, or the cut closes) - for a cut, every PR it produced, the project PR in its own repository and any PR in another repository it opened or submitted (an upstream or third-party PR), merged or closed; a live thread with an unfinished purpose is not a despawn candidate, row or no row - the thread itself holds a row it owns on a `tasks__wait` `kind: resource` wait naming the open PR in `detail`, or stays live without a row. A dirty tree blocks.

writes: the despawn result and the closed row.
