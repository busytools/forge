---
name: forge-skill-graph-audit
description: "Audits the portfolio's cross-references - every skill named at a workflow step exists, every neighbour resolves, and no shipped skill is orphaned - and reports the dangling targets. Use in the monthly review and after any skill rename. Not for scoring a skill (forge-skills-eval), not for the workflow composition itself (forge-review)."
---

# forge-skill-graph-audit

Not for scoring a skill (forge-skills-eval), not for the workflow composition itself (forge-review).

Board: the audit result in the portfolio ledger.

## Step 1

Build the graph: every workflow to the leaves its steps name, and every leaf to the neighbours it names. Count each skill both ways - by its full name and by its bare name - because each fails differently: a full-name count misses a step that names a target by its bare name, and a bare count matches ordinary words. Read a zero as a prompt to look, never as a verdict, and confirm a reference known to exist was found before trusting a clean report.

writes: the graph.

## Step 2

Classify before calling anything dangling: a name with no asset is a broken reference, a reference to a retired name is a stale one, and a skill nothing names is an orphan only after the deliberate leaves are excluded - one reached through another leaf's hand-off, a starting skill, or one a workflow step alone names. A skill that many steps and neighbours name is load-bearing, so its rename is the whole caller list, not one line.

writes: the findings.

## Step 3

Return the fix per dangling edge and per true orphan: the step or neighbour line to correct, the caller list for a rename, or the retirement with its reason. A rename lands with every caller updated in the same change, so a later audit reads a clean graph rather than a new set of stale names.

writes: the audit report.
