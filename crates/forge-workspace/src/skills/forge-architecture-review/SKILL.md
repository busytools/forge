---
name: forge-architecture-review
description: "Reads a change for architecture - coupling, boundaries, ownership and ADR fit - and returns the structural finding with an alternative. Use when the user says review the architecture, or when a spec or diff moves a boundary. Not for a fresh system design (a design), not for the per-language axes (forge-review selects those)."
---

# forge-architecture-review

Not for a fresh system design, the language axes.

Board: the spec's risks or the ledger.

## Step 1

Read the change's boundary moves and its ADR context.

writes: the boundary note.

## Step 2

Check coupling, data ownership and dependency direction.

writes: the findings.

## Step 3

Return the finding with the alternative and its cost.

writes: the axis report.
