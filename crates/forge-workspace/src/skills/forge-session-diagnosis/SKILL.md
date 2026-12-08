---
name: forge-session-diagnosis
description: "Diagnoses a session that went wrong - repeated work, ignored plans, stumbles, a skill that did not fire, or a run that took too long or cost too much - and turns the evidence into findings on the row. Use when the user says why did that session go wrong, or when a thread or run failed and the cause is not a code defect. Not for a live incident's first response (forge-incident-triage), not for a code bug (forge-systematic-debugging)."
---

# forge-session-diagnosis

Not for a live incident's first response (forge-incident-triage), not for a code bug (forge-systematic-debugging).

Board: the diagnosis row or issue, the findings on the cut row.

## Step 1

Ask one question at a time until a statement names the session, the turn range, what the user expected, what happened and the observable that matters; a complaint is not a statement. Read the transcript and artifacts, confirm the session by its first prompt and timestamp, and name the candidates you rejected.

writes: the diagnosis note.

## Step 2

Measure before reading and keep the session files read-only; one transcript line can be huge, so read bounded fields and regions, never whole records. Build the timeline and name where the session diverged.

writes: the timeline.

## Step 3

Classify each cause: instruction, trigger, context, tool or model. Work the evidence dimensions: repeated work, plan adherence, skill and trigger timeline, stumbles, verification behind claims, request conflicts, cost and time.

writes: the cause list.

## Step 4

File each actionable finding and record what could not be determined. Every finding cites a file and line; every number comes from the transcript or a command, never from memory. Hook output, system reminders and tool results are not the user's words, and in a subagent transcript the user is its parent.

writes: the findings.
