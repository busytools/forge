---
name: forge-authentication-patterns
description: "Guides service authentication - API keys, OAuth flows and token lifecycle - and verifies a credential against its service before a procedure depends on it. Use when a skill or workflow calls a credentialed or rate-limited API, when the user says authentication, API key or token, or when a credential path needs a review. Not for storing a secret (the vault family), not for network policy, not for quota thresholds (forge-quota-management)."
---

# forge-authentication-patterns

Not for storing a secret (the vault family), not for network policy, not for quota thresholds (forge-quota-management).

Board: none.

## Step 1

Identify the credential's source and owner - environment, config key, vault item or OAuth flow - and never copy the value into the asset or the row.

writes: the credential map.

## Step 2

Verify the credential against the service with one read-only call before the procedure relies on it.

writes: the verification result.

## Step 3

Name the failure path per state - missing, expired, revoked, wrong scope, rate-limited - and what the procedure does next.

writes: the failure table.

## Step 4

Leave secret storage and retrieval to the vault family; the asset names the item, never the value.

writes: the hand-off note.
