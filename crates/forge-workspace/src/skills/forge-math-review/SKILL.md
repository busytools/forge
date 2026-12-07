---
name: forge-math-review
description: "Checks numeric and algorithmic code for correctness and stability - overflow, precision, ordering, units and edge values - with a counterexample per finding. Use when a diff changes arithmetic, a model or an algorithm. Not for performance (forge-performance-review), not for general logic (forge-bug-review)."
---

# forge-math-review

Not for forge-performance-review, forge-bug-review.

Board: the axis result.

## Step 1

Read the arithmetic, units and ranges.

writes: the range note.

## Step 2

Construct the edge or counterexample.

writes: the counterexample.

## Step 3

Return findings with the corrected expression.

writes: the axis report.
