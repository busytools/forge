---
name: forge-evaluation-framework
description: "Scores a set against a rubric - weighted criteria, thresholds and a verdict per item - for a review judge or the skill portfolio. Use when findings must be ranked or skills scored, or when the user says score this or rubric. Not for the review's axes (forge-review), not for a single finding's severity (the judge's own judgement)."
---

# forge-evaluation-framework

Not for the review's axes (forge-review), not for a single finding's severity (the judge's own judgement).

Board: the judge's rubric in the ledger, the portfolio scores in the ledger.

## Step 1

Define the criteria and their weights.

writes: the rubric.

## Step 2

Score each item against each criterion.

writes: the score table.

## Step 3

Apply the threshold and return the verdict.

writes: the verdict.
