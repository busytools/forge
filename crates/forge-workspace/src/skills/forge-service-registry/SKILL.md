---
name: forge-service-registry
description: "Keeps a registry of the external services a procedure calls - one row per service with its health check, quota rule and usage log - and selects a healthy one on every call. Use when a workflow talks to more than one external service, when the user says register the service, or when a call needs failover. Not for one credential's flow (forge-authentication-patterns), not for the log format alone (forge-usage-logging), not for a single fixed endpoint."
---

# forge-service-registry

Not for one credential's flow (forge-authentication-patterns), not for the log format alone (forge-usage-logging), not for a single fixed endpoint.

Board: none.

## Step 1

Register each service with its endpoint, credential source, health check, timeout and the capability requirements a caller may state.

writes: the registry rows.

## Step 2

Define selection: capability first, then health, then quota headroom, then declared cost.

writes: the selection rule.

## Step 3

Define failover and the report when every service is unhealthy: a failing service opens its breaker for a cooldown and is probed once before traffic returns, and a health check stays cheap and periodic rather than per call.

writes: the failover path.

## Step 4

Log one usage entry per call with forge-usage-logging, carrying the service, the outcome, the duration and the units, and no secret.

writes: the log entries.
