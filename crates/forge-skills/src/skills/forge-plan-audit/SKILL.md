---
name: forge-plan-audit
description: "Audits a spec or plan for readiness and comprehension - zero decisions left to the implementer, every step with a file, an action and an acceptance. Use before implementation and after a re-scope. Not for writing the plan (forge-spec)."
---

# forge-plan-audit

Not for writing the plan (forge-spec).

Board: the audit result.

## Step 1

Dispatch forge-readiness-reviewer; readiness also checks the TLDR block exists and, for a plan, the task index table.

writes: the readiness report.

## Step 2

Dispatch forge-comprehension-reviewer when the plan is also for the user.

writes: the comprehension report.

## Step 3

Record the findings on the row; the thread fixes.

writes: the row's audit result.
