---
name: forge-code-refinement
description: "Reads a change for duplication, efficiency and architectural fit, and proposes the smallest refactor that removes the debt. Use when the user says refine the code or simplify, or when a diff repeats a shape. Not for a behavior change, not for the style lint (the build's linter)."
---

# forge-code-refinement

Not for a behavior change, the style lint.

Board: the axis result.

## Step 1

Find the duplication and the inefficient shape.

writes: the list.

## Step 2

Propose the smallest refactor with no behavior change.

writes: the proposals.

## Step 3

Return findings with the before and after shape.

writes: the axis report.
