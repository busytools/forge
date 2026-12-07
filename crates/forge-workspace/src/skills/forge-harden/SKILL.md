---
name: forge-harden
description: "Hardens a change against the OWASP and CWE classes with a concrete remediation per finding. Use when the user says harden or security audit, or when a diff adds an entry point, a credential path or a parser. Not for the security reviewer's attack-path lens, which is the default; this axis is the remediation pass."
---

# forge-harden

Not for the security reviewer agent.

Board: the axis result and the ledger.

## Step 1

Read the change's untrusted inputs and trust boundaries.

writes: the boundary note.

## Step 2

Check injection, auth, secrets, deserialization and dependency classes.

writes: the findings.

## Step 3

Return each finding with the concrete remediation.

writes: the axis report.
