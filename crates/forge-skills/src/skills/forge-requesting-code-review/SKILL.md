---
name: forge-requesting-code-review
description: "Prepares a change for review - the size gate, the base and the head, the diff the reviewers read, the ledger's starting state and the project's review policy. Use when a PR or local head is ready, when the user says review this or ready for review, or when a thread reaches verification. Not for dispatching the axes (forge-review), not for the fixes (the fix owner)."
---

# forge-requesting-code-review

Not for dispatching the axes (forge-review), not for the fixes (the fix owner).

Board: the reviewed range and the ledger start on the row.

## Step 1

Run the size gate and record a user-granted waiver. Review is due after each slice, after a major change and before merge, not only at the end.

writes: the size verdict.

## Step 2

Resolve the base (origin/HEAD, upstream, then HEAD~1) and the head; name the rung. The base is the merge-base or the commit the slice started from, never HEAD~1 over a multi-commit slice.

writes: the range on the row.

## Step 3

Check the change is local or a PR, and that CI is at the head where a push happened. Build the reviewer's packet: what changed, the requirements or plan, the acceptance and the range; the reviewer gets that packet, never the session history, and reads the head read-only.

writes: the readiness note.
