---
name: forge-requesting-code-review
description: "Prepares a change for review - the size gate, the base and the head, the diff the reviewers read, the ledger's starting state and the project's review policy. Use when a PR or local head is ready, when the user says review this or ready for review, or when a thread reaches verification. Not for dispatching the axes (forge-review), not for the fixes (the fix owner)."
---

# forge-requesting-code-review

Not for dispatching the axes (forge-review), not for the fixes (the fix owner).

Board: the reviewed range and the ledger start on the row.

## Step 1

Run the size gate and record a user-granted waiver.

writes: the size verdict.

## Step 2

Resolve the base (origin/HEAD, upstream, then HEAD~1) and the head; name the rung.

writes: the range on the row.

## Step 3

Check the change is local or a PR, and that CI is at the head where a push happened.

writes: the readiness note.
