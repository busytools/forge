---
name: forge-land
description: "Puts the deferred findings to the user and merges the anchored cut when the user presses (or under the push-and-merge override the user granted), then closes the row and despawns the thread once the purpose it was spawned for is finished (or the cut closes - refused or abandoned, which releases its thread even while a PR is open). Use when the anchor is clean and a feature's look is recorded. Not for the push or the anchor (forge-anchor), not for opening the thread (forge-thread-lifecycle)."
---

# forge-land

Not for the push or the anchor (forge-anchor), not for opening the thread (forge-thread-lifecycle).

Board: the merge SHA and the close.

## Step 1

Mint the deferred-findings question on the cut's row with `tasks__wait` first, and put it to the user: "defer these, or fold them into the same PR now?"; the seat holding the row asks a needed-now question directly at once with `AskUserQuestion` - you on a row you hold, and on a thread's row you tell the holding thread to ask, and it records the answer with `tasks__answer` (for a gone holder's or unowned row, take it over with `tasks__update` `owner: "orchestrator"` before minting); a push-and-merge override decides alone.

writes: the user's answer on the row.

## Step 2

The user presses, or the project's push-and-merge override lets the orchestrator merge on CI green at the anchored SHA. A thread never merges.

writes: the merge SHA.

## Step 3

Close the row; despawn the thread only once the purpose it was spawned for is finished. If the cut opened another PR beyond the one just merged - an upstream or third-party PR in another repository it opened or submitted - the purpose is unfinished: keep the thread live until that PR merges or closes, unless the cut closes - refused or abandoned, which releases its thread even while that PR is open; the thread may hold a row it owns (created with `tasks__create` if the cut row is closed) on a `tasks__wait` `kind: resource` wait naming that PR in `detail`, or live without a row.

writes: the close record.
