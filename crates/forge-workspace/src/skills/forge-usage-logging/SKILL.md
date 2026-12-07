---
name: forge-usage-logging
description: "Records structured usage for a procedure - one entry per call with the session, action, units, cost and outcome, in a log that can be queried - so a run's cost and history are auditable. Use when a workflow calls a paid or rate-limited service, when the user says usage log or audit trail, or when a monthly review needs usage counts. Not for the debug trace (tracing), not for the limit handling itself (forge-quota-management)."
---

# forge-usage-logging

Not for the debug trace (tracing), not for the limit handling itself (forge-quota-management).

Board: none.

## Step 1

Define the entry shape: timestamp, session, service, action, units, cost, outcome.

writes: the entry schema.

## Step 2

Log one entry at the point of the call, never reconstructed later.

writes: the log lines.

## Step 3

Query the log for the period the review or the quota check needs.

writes: the usage table.

## Step 4

State where the log lives and its retention.

writes: the storage note.
