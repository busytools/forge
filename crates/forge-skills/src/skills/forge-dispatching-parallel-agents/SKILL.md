---
name: forge-dispatching-parallel-agents
description: "Use this skill before sending more than one independent question to parallel agents - read-only work, the user says in parallel or fan out, or a review needs several axes in one pass: it gives each agent one bounded question, the output shape and the sources it may use, and merges the answers while writes stay serialized. Not for file-disjoint build slices (forge-subagent-driven-development), not for the review loop itself (forge-review-loop)."
---

# forge-dispatching-parallel-agents

Not for file-disjoint build slices (forge-subagent-driven-development), not for the review loop itself (forge-review-loop).

Board: the axis list or the research note on the row.

## Step 1

Assert the work is read-only and file-disjoint; if not, serialize it. Group failures by domain: unrelated ones fan out, related ones are investigated together first.

writes: the split decision.

## Step 2

Write each agent's charter: one question, output shape, sources, boundaries, the exact error or input to start from, and what it must not touch. Name the type on each dispatch: the implementer family for an edit (forge-rust-implementer, forge-ts-implementer, forge-python-implementer, forge-implementer) or forge-frontend-builder for a visible UI change, Explore or forge-source-researcher for read-only research, the forge reviewers for review; never general-purpose where a forge agent or Explore fits.

writes: the charters.

## Step 3

Dispatch every agent in one turn so they run concurrently. Every subagent dispatch runs backgrounded (`run_in_background: true`), never foreground, even when the next step waits on the result: a foreground dispatch keeps your turn open and queues every message sent to you until the subagent returns, while a backgrounded one leaves your turn free and its completion notification brings the result.

writes: the reports.

## Step 4

Merge duplicates and contradictions; record the settled answer.

writes: the merged answer.

## Step 5

Check the combined result: no two agents changed the same file or resource, the project's check passes on the merged work, and a sample of each report's claims holds.

writes: the verification note.
