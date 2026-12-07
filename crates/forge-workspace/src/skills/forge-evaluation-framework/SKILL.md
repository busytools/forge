---
name: forge-evaluation-framework
description: "Scores a set against a rubric - weighted criteria, thresholds and a verdict per item - for a review judge or the skill portfolio. Use when findings must be ranked or skills scored, or when the user says score this or rubric. Not for the review's axes (forge-review), not for a single finding's severity (the judge's own judgement)."
---

# forge-evaluation-framework

Not for the review's axes (forge-review), not for a single finding's severity (the judge's own judgement).

Board: the judge's rubric in the ledger, the portfolio scores in the ledger.

## Step 1

Define the criteria, their weights and the anchored scale: what each score band means, with a worked example at each anchor. Normalise the metrics to one scale before weighting them, and state the method.

writes: the rubric.

## Step 2

Score each item against each criterion and compute the weighted total; report the per-criterion vector beside the aggregate, and pair every gating score with one check the score does not include - a held-out test, a run on real input, or a reviewer's read.

writes: the score table.

## Step 3

Apply the threshold and return the verdict; a critical criterion below its floor rejects regardless of the total. Vary the weights by a stated margin and re-rank - a ranking whose top items flip is not proven and needs more evidence - and do not inflate a score past its anchored example.

writes: the verdict.
