---
name: forge-systematic-debugging
description: "Runs a four-phase root-cause method - reproduce the bug, prove causation, fix the cause, revert every diagnostic, add the regression test. Use when the user says debug, why is this failing or root cause, or when a bug report arrives with a repro. Not for a live incident's first triage (forge-incident-triage), not for review (forge-review)."
---

# forge-systematic-debugging

Not for a live incident's first triage (forge-incident-triage), not for review (forge-review).

Board: a row or issue for the defect, the root cause in its detail.

## Step 1

Reproduce with the exact input or state that fails; capture the output.

writes: the repro.

## Step 2

Prove causation: trace the path and name the mechanism, not the symptom.

writes: the causation note.

## Step 3

Fix the cause and revert every diagnostic, trace print and temporary assert.

writes: the fix and the reverted diagnostics.

## Step 4

Add the regression test and run it.

writes: the regression test and the row's root cause.
