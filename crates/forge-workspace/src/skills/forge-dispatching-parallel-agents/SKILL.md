---
name: forge-dispatching-parallel-agents
description: "Fans out independent read work to parallel agents and keeps writes serialized - each agent gets one bounded question, the output shape and the sources it may use, and the parent merges the answers. Use when work is independent and read-only, when the user says in parallel or fan out, or when a review needs several axes in one pass. Not for file-disjoint build slices (forge-subagent-driven-development), not for the review loop itself (forge-review-loop)."
---

# forge-dispatching-parallel-agents

Not for file-disjoint build slices (forge-subagent-driven-development), not for the review loop itself (forge-review-loop).

Board: the axis list or the research note on the row.

## Step 1

Assert the work is read-only and file-disjoint; if not, serialize it.

writes: the split decision.

## Step 2

Write each agent's charter: one question, output shape, sources and boundaries.

writes: the charters.

## Step 3

Dispatch in parallel and collect the reports.

writes: the reports.

## Step 4

Merge duplicates and contradictions; record the settled answer.

writes: the merged answer.
