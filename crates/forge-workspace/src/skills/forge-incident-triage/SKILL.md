---
name: forge-incident-triage
description: "Quick-triages an incident and opens a debug thread when it grows. Use when the user reports an outage, a pager, 'it's down' or an incident, and when a monitor event looks like one. Not for diagnosing in depth (forge-incident-diagnoser; the debug thread runs it)."
---

# forge-incident-triage

Not for diagnosing in depth (forge-incident-diagnoser; the debug thread runs it).

Board: the incident row.

## Step 1

Read the evidence and the window.

writes: the incident note.

## Step 2

Quick-triage user impact, blast radius and first action.

writes: the triage line on the row.

## Step 3

If bigger than a triage, open a debug thread in the same turn and hand the user its chat.

writes: the thread row and the hand-off.

## Step 4

Record the evidence on the row.

writes: the row's evidence.
