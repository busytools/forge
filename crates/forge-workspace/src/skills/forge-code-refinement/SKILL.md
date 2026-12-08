---
name: forge-code-refinement
description: "Reads a change for duplication, efficiency and architectural fit, and proposes the smallest refactor that removes the debt. Use when the user says refine the code or simplify, or when a diff repeats a shape. Not for a behavior change, not for the style lint (the build's linter)."
---

# forge-code-refinement

Not for a behavior change, the style lint.

Board: the axis result.

The default code reviewer carries the simplification lens; this axis is the broader pass over a change that reads correct but carries debt.

## Step 1

Scan the change across the dimensions: duplication, algorithmic efficiency, clean-code violations (long functions, deep nesting, magic values, generic names), architectural fit (circular imports, layer violations, feature envy), anti-slop (a premature abstraction, a pattern with one participant, a wrapper that only delegates), error handling (bare or broad catches, swallowed errors, happy-path only), and additive bias (a workaround where the root fix is reachable, a test weakened to pass).

writes: the list.

## Step 2

Rank by impact, effort and risk, and propose the smallest refactor per finding that removes the debt without changing behavior. Name the files and lines and the replacement shape.

writes: the proposals.

## Step 3

Return the findings ranked, with the before and after shape and what the refactor does not change.

writes: the axis report.
