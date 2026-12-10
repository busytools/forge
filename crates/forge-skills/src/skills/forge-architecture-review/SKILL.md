---
name: forge-architecture-review
description: "Reads a change for architecture - coupling, boundaries, ownership and ADR fit - and returns the structural finding with an alternative. Use when the user says review the architecture, or when a spec or diff moves a boundary. Not for a fresh system design (a design), not for the per-language axes (forge-review selects those)."
---

# forge-architecture-review

Not for a fresh system design, the language axes.

Board: the spec's risks or the ledger.

## Step 1

Read the change's boundary moves, the intent behind them and the ADR context: which decisions are accepted, whether an accepted record is amended rather than superseded, and whether the change needs a new record.

writes: the boundary note.

## Step 2

Check coupling, data ownership, dependency direction, layering and circularity. Draw the interaction before and after and mark every new edge. Check the principles the change can break: a reach-through chain the boundary was meant to stop, input validation at an entry point, least privilege on a new capability, and a repeated query or N+1 introduced on a hot path.

writes: the findings.

## Step 3

Check the change against the recorded invariants: an accepted decision, a boundary no import crossed before, a data-flow direction, a public contract or a pattern that sat alone. When one conflicts, do not pick a resolution: present preserve, layer and revise with what each costs, and escalate to the user.

writes: the invariant note.

## Step 4

Apply the ceremony lens: a mapper whose fields all copy one to one, twin types across layers, a DTO no external contract pins, and an interface with one implementation and no test double. Name the need each serves today. A mapper at an IO boundary is load-bearing even when it looks like a passthrough, and is not a finding.

writes: the ceremony findings.

## Step 5

Return each structural finding with its alternative, the cost of each direction and a verdict.

writes: the axis report.
