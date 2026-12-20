---
name: forge-receiving-code-review
description: "Handles review findings - reproduces each at the named SHA, verifies the claim before agreeing, fixes in one commit per finding, and answers with what changed. Use when findings arrive, when the user says review feedback or findings, or when the review loop returns. Not for adjudicating a disagreement (the review judge), not for running the review (forge-review)."
---

# forge-receiving-code-review

Not for adjudicating a disagreement (the review judge), not for running the review (forge-review).

Board: each finding's state in the ledger.

## Step 1

Read every finding before acting. For each, reproduce or refute it at the named SHA; ask about any item that is unclear rather than implementing the clear half, because partial understanding implements the wrong thing.

writes: the finding verdict.

## Step 2

Push back with evidence when a finding does not hold; never agree blindly, and check a do-it-properly suggestion against actual use before adding what nothing calls.

writes: the reply.

## Step 3

Fix in one commit per finding, naming the finding in the subject; order blocking issues first, then simple, then complex; a fix gets a test only when the defect can recur, and the suite stays green. The fix owner dispatches the edit to implementer-family subagents or forge-frontend-builder for a visible UI change (forge-rust-implementer, forge-ts-implementer, forge-python-implementer or forge-implementer, one per file-disjoint batch) unless a named inline exception applies.

writes: the fix commits.

## Step 4

Update the ledger state and hand back the new head; reply where the finding lives, stating the fix rather than thanks. If a pushback was wrong, say so factually and fix.

writes: the ledger update.
