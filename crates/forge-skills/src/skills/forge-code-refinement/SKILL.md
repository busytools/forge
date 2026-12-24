---
name: forge-code-refinement
description: "Reads a change for duplication, efficiency and architectural fit, and proposes the smallest refactor that removes the debt. Use when the user says refine the code or simplify, or when a diff repeats a shape. Not for a behavior change, not for the style lint (the build's linter)."
---

# forge-code-refinement

Not for a behavior change, the style lint.

Board: the axis result.

The default code reviewer carries the simplification lens; this axis is the broader pass over a change that reads correct but carries debt. It is **advisory**: it never edits a file and never auto-applies a fix. Every finding returns to the review ledger (the cut's row) for its owner to act on.

## Step 1 - Gather the diff

Run `git diff @{upstream}...HEAD` (or `git diff main...HEAD` / `git diff HEAD~1` if there's no upstream) to get the unified diff under review. If there are uncommitted changes, or the range diff is empty, also run `git diff HEAD` and include the working-tree changes in scope - the review often runs before the commit. If a PR number, branch name or file path was passed as an argument, review that target instead. Treat this diff as the review scope.

writes: the diff under review and its range.

## Step 2 - The four angles

Review the diff from four independent angles, one per lens, and have each return its findings with `file`, `line`, a one-line `summary`, and the concrete cost (what is duplicated, wasted, or harder to maintain):

- **Reuse.** Flag new code that re-implements something the codebase already has - grep shared and utility modules and files adjacent to the change, and name the existing helper to call instead.
- **Simplification.** Flag unnecessary complexity the diff adds: redundant or derivable state, copy-paste with slight variation, deep nesting, dead code left behind. Name the simpler form that does the same job.
- **Efficiency.** Flag wasted work the diff introduces: redundant computation or repeated I/O, independent operations run sequentially, blocking work added to startup or hot paths. Also flag long-lived objects built from closures or captured environments - they keep the entire enclosing scope alive for the object's lifetime (a memory leak when that scope holds large values); prefer a type that copies only the fields it needs. Name the cheaper alternative.
- **Altitude.** Check that each change fixes the root cause at the right depth rather than patching a symptom with a fragile bandaid. Special cases layered on shared infrastructure are a sign the fix isn't deep enough - prefer the simpler, more general change to the underlying mechanism over adding special cases, and name that change.

writes: the four-angle findings.

## Step 3 - Integrate with the forge dimensions

Fold the four angles together with the dimensions this axis already carries: duplication, algorithmic efficiency, clean-code violations (long functions, deep nesting, magic values, generic names), architectural fit (circular imports, layer violations, feature envy), anti-slop (a premature abstraction, a pattern with one participant, a wrapper that only delegates), error handling (bare or broad catches, swallowed errors, happy-path only), and additive bias (a workaround where the root fix is reachable, a test weakened to pass). Dedup findings that point at the same line or mechanism.

writes: the ranked list.

## Step 4 - Propose, do not apply

Rank by impact, effort and risk, and propose the smallest refactor per finding that removes the debt without changing behavior. Name the files and lines and the replacement shape. Note any finding whose fix would change intended behavior, require changes well outside the reviewed diff, or that you judge to be a false positive as skipped rather than arguing with it.

Return the findings ranked, with the before and after shape and what the refactor does not change. Do not edit the code and do not auto-apply any fix: the findings return to the review ledger (the cut's row) for the thread to dispatch.

writes: the axis report and its ledger entries.
