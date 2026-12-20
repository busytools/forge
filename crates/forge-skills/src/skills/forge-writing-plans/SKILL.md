---
name: forge-writing-plans
description: "Turns a spec into an implementation plan - numbered steps with the file, the action and the acceptance each time, the check that proves each step, and no decision left to the implementer. Use when the user says write the plan, plan this or break this down, or when a thread has a spec and needs the plan. Not for the spec itself (forge-spec), not for auditing the plan (forge-plan-audit), not for building (forge-build)."
---

# forge-writing-plans

Not for the spec itself (forge-spec), not for auditing the plan (forge-plan-audit), not for building (forge-build).

Board: the plan link on the cut row.

## Step 1

Read the spec and the agreed direction; confirm the target scope. Map the files the plan creates or modifies and each one's responsibility before writing steps, following the project's existing patterns.

writes: the plan header.

## Step 2

Write the plan file under the project documents directory `plans/` following forge-document's plan skeleton (TLDR table, Global constraints, Task index table, Tasks, Risks and rollback, Review focus), and hand it off by relative path. Write the steps at the smallest unit that carries its own check cycle, each one action with the file, action, acceptance and the command plus expected result that prove it; fold setup and docs into the task whose deliverable needs them. Name each task's Consumes and Produces, because a subagent sees only its own slice. No placeholder: every code step carries the code, and a later task's names and types match what an earlier task produces.

writes: the plan file.

## Step 3

Name the risks and the rollback, and mark the slices that can run in parallel. Carry the spec's global constraints verbatim and the review focus - the behaviours the spec implies that no task's check exercises.

writes: the risk and parallelism section.

## Step 4

Self-review before the audit: every spec requirement maps to a task, no placeholders remain, and the names and types match across tasks.

writes: the self-review result.

## Step 5

Link the plan on the row; the plan is not the build.

writes: the plan link.
