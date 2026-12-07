---
name: forge-friction-detector
description: "Scans a session or a batch for friction - repeated corrections, retried commands, denied permissions, re-reads - and promotes a recurring pattern into a proposed rule or skill change for review. Use in a retrospective, when the user says friction or what keeps going wrong, or when the monthly skill review wants evidence. Not for the review loop (forge-review), not for diagnosing one bad session's cause (forge-session-diagnosis)."
---

# forge-friction-detector

Not for the review loop (forge-review), not for diagnosing one bad session's cause (forge-session-diagnosis).

Board: the friction finding on the monthly review row or an issue.

## Step 1

Scan the transcript for the signal types and count each with its weight: a repeated correction, a denied permission and explicit frustration weigh heavy; a retried command and a failure that recurs weigh medium; a re-read weighs light. The weight ranks the signals; it does not make one line evidence.

writes: the signal table.

## Step 2

Filter noise before anything is scored: a one-off transient failure, a user-chosen exploration, a pattern an existing rule already covers, and a failure of an external tool are logged and excluded. Compare what is left against the recorded patterns: one occurrence is a log line, and a signal seen across sessions is a candidate that graduates.

writes: the pattern list.

## Step 3

Propose each graduation as a rule or skill change for review; the proposal carries the occurrences, the sessions and the recency, and a signal older than the window counts for less. Never edit shipped text directly, and never apply a graduation without the user's approval.

writes: the proposal.

## Step 4

Record the result where the monthly review keeps its findings, and hand a pattern that regresses after graduation to forge-metacognitive-self-mod rather than proposing it again.

writes: the ledger row.
