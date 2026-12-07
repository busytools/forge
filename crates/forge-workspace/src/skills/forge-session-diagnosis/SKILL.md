---
name: forge-session-diagnosis
description: "Diagnoses a session that went wrong - repeated work, ignored plans, stumbles, a skill that did not fire, or a run that took too long or cost too much - and turns the evidence into findings on the row. Use when the user says why did that session go wrong, or when a thread or run failed and the cause is not a code defect. Not for a live incident's first response (forge-incident-triage), not for a code bug (forge-systematic-debugging)."
---

# forge-session-diagnosis

Not for a live incident's first response (forge-incident-triage), not for a code bug (forge-systematic-debugging).

Board: the diagnosis row or issue, the findings on the cut row.

## Step 1

Read the transcript and artifacts; name the session, the window and the symptom.

writes: the diagnosis note.

## Step 2

Build the timeline and name where the session diverged.

writes: the timeline.

## Step 3

Classify each cause: instruction, trigger, context, tool or model.

writes: the cause list.

## Step 4

File each actionable finding and record what could not be determined.

writes: the findings.
