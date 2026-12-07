---
name: forge-math-review
description: "Checks numeric and algorithmic code for correctness and stability - overflow, precision, ordering, units and edge values - with a counterexample per finding. Use when a diff changes arithmetic, a model or an algorithm. Not for performance (forge-performance-review), not for general logic (forge-bug-review)."
---

# forge-math-review

Not for forge-performance-review, forge-bug-review.

Board: the axis result.

The math reviewer agent is the default; this skill is the axis body it falls back to.

## Step 1

Read the arithmetic, the units and the value ranges. Translate the stated requirement into invariants: bounds, conservation, monotonicity, pre- and post-conditions, and a documented tolerance.

writes: the range note.

## Step 2

Check stability: accumulation and catastrophic cancellation, precision and operation order, overflow and underflow, division by a computed zero, unit mismatches, scaling, and whether a random input is seeded and reproducible.

writes: the stability note.

## Step 3

Re-derive the formula and challenge the approximation. State the truncation order and the error bound, and compare the implementation against the definition it claims. State the uncertainty where the result feeds a decision. Construct the edge value or counterexample that breaks it.

writes: the counterexample.

## Step 4

Return each finding with the corrected expression, the input that exposes it and the test that would catch it: a property test on the invariant where one fits, and a tolerance rather than exact equality on a float.

writes: the axis report.
