---
name: forge-anchor
description: "The orchestrator's anchor on a handed-over cut, in the project's push order: with a push-and-merge override, push exactly the reviewed SHA, read CI at that SHA, then the bounded look; without one, the bounded look on the local SHA first (no CI claim yet - the local-first anchor), then the user's look or word, then push the same SHA and read CI at it. The look is one read of the diff (whole for a feature, the ledger's hunks for a fix), the ledger closed, the deferred list accounted for; the anchor findings go on the row. Use when a thread hands over a reviewed head. Not for a review round (forge-review's ordinary track), not for the deferred question or the merge (forge-land)."
---

# forge-anchor

Not for a review round (forge-review's ordinary track), not for the deferred question or the merge (forge-land).

Board: the anchor findings.

## Step 1

Set the order from the project's push-and-merge override: with an override, push exactly the reviewed SHA and read CI at it; without one, do not push yet.

writes: the push state on the row.

## Step 2

Do the bounded look on the head: read the diff once, check the ledger closed, check CI green at the SHA where a push happened, and the deferred list accounted for. A PR branch that conflicts with its base gets no workflow run at all and `gh pr checks` answers "no checks reported" - not slow CI. Check `gh pr view <n> --json mergeable,mergeStateStatus` (CONFLICTING / DIRTY) or, after `git fetch origin`, `git merge-tree --write-tree <head> origin/main`; a conflict is an anchor finding for the cut's fix owner, which runs `git fetch origin` and merges `origin/main` into the branch with a GPG-signed commit on its local branch; the fix owner reports the new head rather than pushing it, the new head needs CI, the user's look again and a fresh bounded read, and its push follows the project's push policy.

writes: the read note.

## Step 3

Write the anchor findings on the row; a pointable in-scope finding goes to the fix owner, and the new head needs the user's look again and a fresh bounded read, not a new round.

writes: the anchor findings.

## Step 4

Without an override, take the user's look or word, then push exactly the same SHA and read CI at it. A conflicted branch gets no workflow run there either: apply Step 2's check and raise the conflict as an anchor finding for the fix owner; the fix owner runs `git fetch origin` and merges `origin/main` into the branch with a GPG-signed commit on its local branch and reports the new head, which needs CI, the user's look again and a fresh bounded read, and its push follows the project's push policy.

writes: the pushed SHA, the CI verdict and any conflict anchor finding.

## Step 5

Ready for the deferred question and the merge.

writes: the ready state on the row.
