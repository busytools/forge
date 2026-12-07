---
name: forge-api-review
description: "Reviews an API surface for design and consistency - names, types, errors, evolution and the contract a caller sees - with a finding per issue and a failure scenario. Use when the user says review the API or public surface, or when a diff changes an exported interface. Not for the Rust, Go or TypeScript family agents, which are the default; this axis is for a surface with no matching family agent."
---

# forge-api-review

Not for the language family agents.

Board: the axis result in the ledger.

## Step 1

Read the exported surface and its callers.

writes: the surface list.

## Step 2

Check naming, types, error identity and evolution rules.

writes: the findings.

## Step 3

Return each finding with the failure it causes.

writes: the axis report.
