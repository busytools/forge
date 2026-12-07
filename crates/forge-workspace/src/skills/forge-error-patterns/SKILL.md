---
name: forge-error-patterns
description: "Applies the error-handling bar - typed errors at library boundaries, anyhow at orchestration, no swallowed results, no unwrap outside tests - and reports each deviation with its failure. Use when a diff adds or changes error paths, or when the build or review reads control flow. Not for security classes (forge-harden), not for logging policy."
---

# forge-error-patterns

Not for security classes (forge-harden), not for logging policy.

Board: the finding in the ledger when it is a review axis.

## Step 1

Read every changed error path and its caller.

writes: the path list.

## Step 2

Check identity, wrapping and propagation.

writes: the findings.

## Step 3

Return each with the failure it would hide.

writes: the axis report.
