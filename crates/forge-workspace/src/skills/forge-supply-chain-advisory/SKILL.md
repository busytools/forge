---
name: forge-supply-chain-advisory
description: "Audits dependencies and build artifacts - pinned versions, provenance, lockfile deltas, and what a new dependency pulls in. Use when a diff changes a manifest or lockfile, or when the user says supply chain or dependency audit. Not for vulnerability scanning alone (forge-harden), not for release provenance (the release auditor)."
---

# forge-supply-chain-advisory

Not for vulnerability scanning alone (forge-harden), not for release provenance (the release auditor).

Board: the dependency finding in the ledger.

## Step 1

Read the manifest and lockfile delta; name every added, removed or version-changed dependency, whether the lockfile is checked in and hash-pinned, and whether an unpinned resolve or a hash mismatch is part of the change.

writes: the dependency list.

## Step 2

Check maintenance - release history and an answered issue tracker - pinning, provenance and transitive weight; a new build script or macro dependency runs at build time and is a surface in its own right.

writes: the risk notes.

## Step 3

Return findings with the safe replacement or pin. For a compromised version, freeze it, exclude it and regenerate the lock; when a payload could have run, treat every credential the build could reach as exposed and rotate in blast-radius order - cloud, data, ssh, tokens. Advisory databases lag the incident, so say when the hash is the only defense in the window.

writes: the axis report.
