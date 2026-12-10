---
name: forge-authentication-patterns
description: "Guides service authentication - API keys, OAuth flows and token lifecycle - and verifies a credential against its service before a procedure depends on it. Use when a skill or workflow calls a credentialed or rate-limited API, when the user says authentication, API key or token, or when a credential path needs a review. Not for storing a secret (the vault family), not for network policy, not for quota thresholds (forge-quota-management)."
---

# forge-authentication-patterns

Not for storing a secret (the vault family), not for network policy, not for quota thresholds (forge-quota-management).

Board: none.

## Step 1

Identify the credential's source and owner - environment, config key, vault item or OAuth flow - and never copy the value into the asset or the row; a local credential file's permissions are part of the check.

writes: the credential map.

## Step 2

Verify the credential against the service with one read-only call before the procedure relies on it: present, unexpired, scoped, reachable and able to make the one capability call the procedure needs. Reuse a recent verification within its window instead of probing every call.

writes: the verification result.

## Step 3

Name the failure path per state - missing, expired, revoked, wrong scope, rate-limited, network - and what the procedure does next: refresh once, then re-authenticate, then try the declared secondary method, then stop with a message the person can act on.

writes: the failure table.

## Step 4

Leave secret storage and retrieval to the vault family; the asset names the item, never the value, and nothing logs, echoes or commits a credential.

writes: the hand-off note.
