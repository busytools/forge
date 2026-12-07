---
name: forge-finishing-a-development-branch
description: "Finishes a branch - merge, open the PR, keep it or discard it - with the user's approval on record, the deferred list accounted for and the merge at the reviewed SHA. Use when implementation is complete and the change is ready to land. Not for the deferred question and merge sequence (forge-land), not for the review (forge-review)."
---

# forge-finishing-a-development-branch

Not for the deferred question and merge sequence (forge-land), not for the review (forge-review).

Board: the merge SHA and the close record.

## Step 1

Confirm the reviewed SHA and the approval on record; run the project's full suite on that tree and, after a local merge, on the merged result. A red keeps the branch and worktree in place.

writes: the approval note.

## Step 2

Confirm the base branch the work forked from; do not assume it. Choose merge, PR, keep or discard and state the reason; discard is only on the user's explicit request, naming the commits it destroys.

writes: the disposition.

## Step 3

Merge at the reviewed SHA, or hand the PR over, and close the row. A rejected push means the remote moved: investigate, never force-push without the user's word.

writes: the merge SHA.
