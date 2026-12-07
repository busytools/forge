---
name: forge-receiving-code-review
description: "Handles review findings - reproduces each at the named SHA, verifies the claim before agreeing, fixes in one commit per finding, and answers with what changed. Use when findings arrive, when the user says review feedback or findings, or when the review loop returns. Not for adjudicating a disagreement (the review judge), not for running the review (forge-review)."
---

# forge-receiving-code-review

Not for adjudicating a disagreement (the review judge), not for running the review (forge-review).

Board: each finding's state in the ledger.

## Step 1

For each finding, reproduce or refute it at the named SHA.

writes: the finding verdict.

## Step 2

Push back with evidence when a finding does not hold; never agree blindly.

writes: the reply.

## Step 3

Fix in one commit per finding, naming the finding in the subject.

writes: the fix commits.

## Step 4

Update the ledger state and hand back the new head.

writes: the ledger update.
