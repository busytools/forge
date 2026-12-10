---
name: forge-api-review
description: "Reviews an API surface for design and consistency - names, types, errors, evolution and the contract a caller sees - with a finding per issue and a failure scenario. Use when the user says review the API or public surface, or when a diff changes an exported interface. Not for the Rust, Go or TypeScript family agents, which are the default; this axis is for a surface with no matching family agent."
---

# forge-api-review

Not for the language family agents.

Board: the axis result in the ledger.

The family agents are the default where one covers the surface; this axis carries an exported interface none of them owns.

## Step 1

Inventory the exported surface and its callers: public functions and types, the feature gates they sit behind, the stability each promises and the version that introduced it.

writes: the surface list.

## Step 2

Compare the surface against itself and against two well-designed public interfaces in the same language. Check naming and parameter order, optional defaults, return and error shapes, pagination and collection shapes, duplicate surfaces, and internal types leaking into a public signature.

writes: the findings.

## Step 3

Check evolution: the deprecation attribute, the replacement named, the removal timeline, and the changelog and migration notes a caller needs. Check the reference documentation covers an entry point, an example and every public item.

writes: the evolution note.

## Step 4

Return each finding with the caller failure it causes and a verdict: ship, ship with actions, or block.

writes: the axis report.
