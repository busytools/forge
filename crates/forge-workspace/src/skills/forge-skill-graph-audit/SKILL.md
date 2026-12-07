---
name: forge-skill-graph-audit
description: "Audits the portfolio's cross-references - every skill named at a workflow step exists, every neighbour resolves, and no shipped skill is orphaned - and reports the dangling targets. Use in the monthly review and after any skill rename. Not for scoring a skill (forge-skills-eval), not for the workflow composition itself (forge-review)."
---

# forge-skill-graph-audit

Not for scoring a skill (forge-skills-eval), not for the workflow composition itself (forge-review).

Board: the audit result in the portfolio ledger.

## Step 1

Build the graph: workflows to leaves, leaves to neighbours.

writes: the graph.

## Step 2

Find dangling names and orphans.

writes: the findings.

## Step 3

Return the fix per dangling edge.

writes: the audit report.
