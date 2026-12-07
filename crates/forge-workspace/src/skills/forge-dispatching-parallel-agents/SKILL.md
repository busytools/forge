---
name: forge-dispatching-parallel-agents
description: "Fans out independent read work to parallel agents and keeps writes serialized - each agent gets one bounded question, the output shape and the sources it may use, and the parent merges the answers. Use when work is independent and read-only, when the user says in parallel or fan out, or when a review needs several axes in one pass. Not for file-disjoint build slices (forge-subagent-driven-development), not for the review loop itself (forge-review-loop)."
---

# forge-dispatching-parallel-agents

Not for file-disjoint build slices (forge-subagent-driven-development), not for the review loop itself (forge-review-loop).

Board: the axis list or the research note on the row.

## Step 1

Assert the work is read-only and file-disjoint; if not, serialize it. Group failures by domain: unrelated ones fan out, related ones are investigated together first.

writes: the split decision.

## Step 2

Write each agent's charter: one question, output shape, sources, boundaries, the exact error or input to start from, and what it must not touch.

writes: the charters.

## Step 3

Dispatch every agent in one turn so they run concurrently, and collect the reports.

writes: the reports.

## Step 4

Merge duplicates and contradictions; record the settled answer.

writes: the merged answer.

## Step 5

Check the combined result: no two agents changed the same file or resource, the project's check passes on the merged work, and a sample of each report's claims holds.

writes: the verification note.
