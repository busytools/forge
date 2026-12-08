---
name: forge-blast-radius
description: "Enumerates what a change touches before it is made - callers, modules, tests, data and config - and walks the consequences beyond the crate. Use when the user says what will this touch or blast radius, or when a spec names its target scope. Not for a code-graph merge gate, which forge does not ship; the spec's file boundary is the output."
---

# forge-blast-radius

Not for a code-graph merge gate.

Board: the spec's target scope and file boundary.

## Step 1

Show the working tree's change set and enumerate every direct reference to the changed symbols: callers, implementations of a changed trait or interface, tests and fixtures.

writes: the reference list.

## Step 2

Walk the second-order consequences: callers of callers, data shapes that cross a boundary, wire formats, config keys, migrations and generated files.

writes: the consequence list.

## Step 3

Score each affected node on five factors, capped at one: test gap 0.30, security surface 0.20, execution-flow participation 0.25, cross-boundary reach 0.15, caller count 0.10. Mark every affected function with no test. The highest score sets the overall risk.

writes: the risk table.

## Step 4

Write the target scope, the file boundary and the risk table into the spec. Name the tests to add before the change and the callers to re-check after it.

writes: the spec section.
