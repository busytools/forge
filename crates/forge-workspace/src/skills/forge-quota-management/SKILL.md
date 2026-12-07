---
name: forge-quota-management
description: "Handles a rate- or cost-limited API - reads the remaining quota, sets warning and stop thresholds, estimates a call's cost before making it, and degrades or stops cleanly when a limit is reached. Use when a workflow calls an API with a limit, when the user says quota, rate limit or budget, or when a call fails with a limit error. Not for the credential flow (forge-authentication-patterns), not for usage records alone (forge-usage-logging), not for the provider account pool."
---

# forge-quota-management

Not for the credential flow (forge-authentication-patterns), not for usage records alone (forge-usage-logging), not for the provider account pool.

Board: none.

## Step 1

Read the service's limit and the measured remaining quota.

writes: the quota state.

## Step 2

Set the warning and stop thresholds and the per-call estimate rule.

writes: the thresholds.

## Step 3

Name the degradation: wait a stated delay, proceed on cached data, or stop and report.

writes: the degradation policy.

## Step 4

Record the usage the call consumed when the procedure completes.

writes: the usage entry.
