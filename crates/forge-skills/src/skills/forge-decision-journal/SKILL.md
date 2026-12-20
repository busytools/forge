---
name: forge-decision-journal
description: "Records a decision with its tradeoff, the option it closed and the fact that would reopen it, on the row and in the cut's decisions file. Use when a design choice is made, when a reviewer disagreement is ruled, or when the user says record the decision. Not for the handoff (forge-handoff), not for the review ledger (forge-review)."
---

# forge-decision-journal

Not for the handoff (forge-handoff), not for the review ledger (forge-review).

Board: the decision line on the cut row and the decisions file link.

## Step 1

State the decision, the alternatives and the reason in one paragraph; when it supersedes an earlier entry, add a new entry rather than rewriting the old one and link both ways.

writes: the decision entry.

## Step 2

Name the fact that would reopen it and who owns the rerun; a failed approach is an entry too - what happened, the root cause and what changed - written blamelessly.

writes: the reopen condition.

## Step 3

Append to the cut's decisions file at `decisions/YYYY-MM-DD-<slug>-decisions.html` under the project documents directory via forge-document with a stable id (`D1..Dn`) and a status, link the row, commit or PR it came from, and leave the entry append-only from then on.

writes: the file entry.
