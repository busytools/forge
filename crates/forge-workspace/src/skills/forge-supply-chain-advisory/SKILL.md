---
name: forge-supply-chain-advisory
description: "Audits dependencies and build artifacts - pinned versions, provenance, lockfile deltas, and what a new dependency pulls in. Use when a diff changes a manifest or lockfile, or when the user says supply chain or dependency audit. Not for vulnerability scanning alone (forge-harden), not for release provenance (the release auditor)."
---

# forge-supply-chain-advisory

Not for vulnerability scanning alone (forge-harden), not for release provenance (the release auditor).

Board: the dependency finding in the ledger.

## Step 1

Read the manifest and lockfile delta.

writes: the dependency list.

## Step 2

Check maintenance, pinning and transitive weight.

writes: the risk notes.

## Step 3

Return findings with the safe replacement or pin.

writes: the axis report.
