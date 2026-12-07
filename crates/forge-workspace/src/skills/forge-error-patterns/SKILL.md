---
name: forge-error-patterns
description: "Applies the error-handling bar - typed errors at library boundaries, anyhow at orchestration, no swallowed results, no unwrap outside tests - and reports each deviation with its failure. Use when a diff adds or changes error paths, or when the build or review reads control flow. Not for security classes (forge-harden), not for logging policy."
---

# forge-error-patterns

Not for security classes (forge-harden), not for logging policy.

Board: the finding in the ledger when it is a review axis.

## Step 1

Read every changed error path and its caller; classify the failure as transient, permanent, configuration or resource, because the recovery differs.

writes: the path list.

## Step 2

Check identity, wrapping and propagation: an error keeps its identity through a wrap, carries the context a reader needs, and is never swallowed; retry only a transient or resource failure, bounded, with backoff, and only where the operation is idempotent.

writes: the findings.

## Step 3

Return each with the failure it would hide and the action the caller takes next; a degraded result is allowed only when it is stated and marked as degraded.

writes: the axis report.
