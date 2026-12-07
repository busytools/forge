---
name: forge-subagent-driven-development
description: "Builds through fresh subagents - one subagent per task, file-disjoint slices, a review of each slice's report, and a parent that holds the shared decisions. Use when a thread dispatches a build slice, when the user says build through subagents or dispatch the plan, or when a plan has independent tasks. Not for the plan (forge-writing-plans), not for parallel reads alone (forge-dispatching-parallel-agents), not for the review gate (forge-review)."
---

# forge-subagent-driven-development

Not for the plan (forge-writing-plans), not for parallel reads alone (forge-dispatching-parallel-agents), not for the review gate (forge-review).

Board: one row per slice where the cut is large, the parent's row otherwise.

## Step 1

Split the plan into file-disjoint slices, naming each slice's files and acceptance.

writes: the slice list.

## Step 2

Dispatch one fresh subagent per slice with its files, the conventions and the check.

writes: the dispatch records.

## Step 3

Review each subagent's report against the slice acceptance.

writes: the slice verdicts.

## Step 4

Serialize shared files, migrations and shared decisions in the parent.

writes: the serialized changes.
