---
name: forge-systematic-debugging
description: "Runs a four-phase root-cause method - reproduce the bug, prove causation, fix the cause, revert every diagnostic, add the regression test. Invoke this skill for every bug, failure or unexplained behaviour - the user says debug, why is this failing or root cause, or a bug report arrives with a repro; do not attempt a fix before it. Not for a live incident's first triage (forge-incident-triage), not for review (forge-review)."
---

# forge-systematic-debugging

Not for a live incident's first triage (forge-incident-triage), not for review (forge-review).

Board: a row or issue for the defect, the root cause in its detail.

## Step 1

Reproduce with the exact input or state that fails; capture the output and read the whole error. Check what changed - the diff, recent commits, dependencies, environment.

writes: the repro.

## Step 2

Prove causation: trace the data backward to where the bad value or state originates and name the mechanism, not the symptom; fix at the origin. On a multi-component path, instrument each boundary and find which layer breaks before proposing anything; compare with a working example and read the reference completely.

writes: the causation note.

## Step 3

Fix the cause in one change and revert every diagnostic, trace print and temporary assert; validate at each layer the bad value passes through so the bug is structurally impossible, not rejected at one door. A failed hypothesis gets a new hypothesis, not another fix stacked on the first; after three failed fixes stop and question the architecture rather than trying a fourth patch.

writes: the fix and the reverted diagnostics.

## Step 4

Add the regression test and run it; when the cause is genuinely environmental, record what was ruled out, handle it and add the monitoring that would show it next time. Replace an arbitrary timeout with a wait on the condition it stood in for.

writes: the regression test and the row's root cause.
