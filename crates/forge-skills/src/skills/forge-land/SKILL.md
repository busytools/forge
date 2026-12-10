---
name: forge-land
description: "Puts the deferred findings to the user and merges the anchored cut when the user presses (or under the push-and-merge override the user granted), then closes the row and despawns the thread. Use when the anchor is clean and a feature's look is recorded. Not for the push or the anchor (forge-anchor), not for opening the thread (forge-thread-lifecycle)."
---

# forge-land

Not for the push or the anchor (forge-anchor), not for opening the thread (forge-thread-lifecycle).

Board: the merge SHA and the close.

## Step 1

Put the deferred findings to the user: "defer these, or fold them into the same PR now?"; a push-and-merge override decides alone.

writes: the user's answer on the row.

## Step 2

The user presses, or the project's push-and-merge override lets the orchestrator merge on CI green at the anchored SHA. A thread never merges.

writes: the merge SHA.

## Step 3

Close the row and despawn the thread.

writes: the close record.
