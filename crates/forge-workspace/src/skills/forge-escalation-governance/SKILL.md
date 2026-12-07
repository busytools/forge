---
name: forge-escalation-governance
description: "Decides whether a task is escalated to a deeper model or an expert agent - only after the problem is understood, the investigation exhausted and the trade-off stated - and refuses escalation as a substitute for investigation. Use when a session is tempted to escalate, when the user says use a bigger model or escalate, or when repeated failures suggest the approach is wrong rather than the model too weak. Not for choosing a review agent (forge-review), not for spawning a thread (forge-thread-lifecycle)."
---

# forge-escalation-governance

Not for choosing a review agent (forge-review), not for spawning a thread (forge-thread-lifecycle).

Board: the escalation decision on the row when one is taken.

## Step 1

State the problem and the investigation already run; an unresolved cause blocks escalation. Separate a capability gap from a knowledge gap: a knowledge gap is closed with evidence, not a deeper tier, and two coexisting implementations of one concern make a task look harder than it is - count them with a reference search and read both before deciding the tier is short.

writes: the investigation note.

## Step 2

Test the escalation against the legitimate triggers - inherent complexity, several reasoning steps under uncertainty, no existing pattern, high stakes, ambiguity that needs weighing - and the anti-patterns: a hope that a larger tier will figure it out, repeated failures with no cause found, time pressure, and "just to be safe". Where the task decomposes into pieces the current tier can carry, propose the decomposition instead of the escalation.

writes: the trigger match.

## Step 3

State the trade-off: what the deeper tier buys, at what cost, and the fallback; name the subtask that needs it and how its success will be read. Check whether a higher effort setting on the current tier closes the gap first, since a reasoning-depth problem and a tier problem are not the same and the cheaper axis is tried first.

writes: the trade-off.

## Step 4

Record the decision and hand the task to the deeper tier; return to the cheaper tier once the reasoning task is done. When the decision is to stay, record why the current tier is enough, so the question is not reopened without new evidence.

writes: the escalation record.
