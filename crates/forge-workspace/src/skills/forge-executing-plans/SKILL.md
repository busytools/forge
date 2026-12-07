---
name: forge-executing-plans
description: "Executes an approved plan step by step in the current session - works the steps in order, updates the row as the alive signal, runs the check each step proves, and commits one logical unit at a time. Use when the user chose inline execution, when no subagent tool is available, or when a thread goes inline where a subagent cannot. Not for the plan itself (forge-writing-plans), not for the review gate (forge-review), not for the merge (forge-orchestrate)."
---

# forge-executing-plans

Not for the plan itself (forge-writing-plans), not for the review gate (forge-review), not for the merge (forge-orchestrate).

Board: the row's in-progress update per step.

## Step 1

Read the plan and the project's conventions.

writes: the start note.

## Step 2

Work one step at a time; run the step's check before the next.

writes: the step evidence.

## Step 3

Commit one logical unit per step, GPG-signed and local only.

writes: the commits.

## Step 4

Report the local head and the checklist.

writes: the hand-over message.
