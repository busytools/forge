---
name: forge-friction-detector
description: "Scans a session or a batch for friction - repeated corrections, retried commands, denied permissions, re-reads - and promotes a recurring pattern into a proposed rule or skill change for review. Use in a retrospective, when the user says friction or what keeps going wrong, or when the monthly skill review wants evidence. Not for the review loop (forge-review), not for diagnosing one bad session's cause (forge-session-diagnosis)."
---

# forge-friction-detector

Not for the review loop (forge-review), not for diagnosing one bad session's cause (forge-session-diagnosis).

Board: the friction finding on the monthly review row or an issue.

## Step 1

Scan the transcript for the signal types and count each with its weight.

writes: the signal table.

## Step 2

Compare against the recorded patterns; a new one is a candidate, a repeated one graduates.

writes: the pattern list.

## Step 3

Propose each graduation as a rule or skill change for review; never edit shipped text directly.

writes: the proposal.

## Step 4

Record the result where the monthly review keeps its findings.

writes: the ledger row.
