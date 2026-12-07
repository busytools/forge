---
name: forge-executing-plans
description: "Executes an approved plan step by step in the current session - works the steps in order, updates the row as the alive signal, runs the check each step proves, and commits one logical unit at a time. Use when the user chose inline execution, when no subagent tool is available, or when a thread goes inline where a subagent cannot. Not for the plan itself (forge-writing-plans), not for the review gate (forge-review), not for the merge (forge-orchestrate)."
---

# forge-executing-plans

Not for the plan itself (forge-writing-plans), not for the review gate (forge-review), not for the merge (forge-orchestrate).

Board: the row's in-progress update per step.

## Step 1

Read the plan, the spec it argues from and the project's conventions; the row is the ledger, so resume from it after a compaction and never redo a step it records done.

writes: the start note.

## Step 2

Work one step at a time; run the step's check and compare the output with its expected result before the next. Work from the step and its acceptance, not a fresh read of the whole plan.

writes: the step evidence.

## Step 3

Commit one logical unit per step, GPG-signed and local only.

writes: the commits.

## Step 4

Decide plan conflicts, ambiguities and defects against the spec and record each ruling on the row with what it costs if wrong; an unrecorded deviation is a decision made in secret. Keep going without check-ins between steps; only four things stop you: an irreversible or destructive action, a security-sensitive action, a side effect outside the worktree that needs the user (a merge, a push to a shared branch, a publish), and a plan so broken that every path forward is a guess.

writes: the rulings.

## Step 5

Report the local head and the checklist; every check ran and its output was read, and every open item is named.

writes: the hand-over message.
