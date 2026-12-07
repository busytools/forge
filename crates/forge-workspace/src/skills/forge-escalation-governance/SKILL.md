---
name: forge-escalation-governance
description: "Decides whether a task is escalated to a deeper model or an expert agent - only after the problem is understood, the investigation exhausted and the trade-off stated - and refuses escalation as a substitute for investigation. Use when a session is tempted to escalate, when the user says use a bigger model or escalate, or when repeated failures suggest the approach is wrong rather than the model too weak. Not for choosing a review agent (forge-review), not for spawning a thread (forge-thread-lifecycle)."
---

# forge-escalation-governance

Not for choosing a review agent (forge-review), not for spawning a thread (forge-thread-lifecycle).

Board: the escalation decision on the row when one is taken.

## Step 1

State the problem and the investigation already run; an unresolved cause blocks escalation.

writes: the investigation note.

## Step 2

Test the escalation against the legitimate triggers and the anti-patterns.

writes: the trigger match.

## Step 3

State the trade-off: what the deeper tier buys, at what cost, and the fallback.

writes: the trade-off.

## Step 4

Record the decision and hand the task to the deeper tier.

writes: the escalation record.
