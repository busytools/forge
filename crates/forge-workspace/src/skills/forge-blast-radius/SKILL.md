---
name: forge-blast-radius
description: "Enumerates what a change touches before it is made - callers, modules, tests, data and config - and walks the consequences beyond the crate. Use when the user says what will this touch or blast radius, or when a spec names its target scope. Not for a code-graph merge gate, which forge does not ship; the spec's file boundary is the output."
---

# forge-blast-radius

Not for a code-graph merge gate.

Board: the spec's target scope and file boundary.

## Step 1

Enumerate direct references to the changed symbols.

writes: the reference list.

## Step 2

Walk the second-order consequences: callers of callers, data shapes, wire and config.

writes: the consequence list.

## Step 3

Write the target scope and file boundary into the spec.

writes: the spec section.
