---
name: forge-harden
description: "Hardens a change against the OWASP and CWE classes with a concrete remediation per finding. Use when the user says harden or security audit, or when a diff adds an entry point, a credential path or a parser. Not for the security reviewer's attack-path lens, which is the default; this axis is the remediation pass."
---

# forge-harden

Not for the security reviewer agent.

Board: the axis result and the ledger.

## Step 1

Read the change's untrusted inputs and trust boundaries: an entry point, a parser, a credential path, a subprocess, a file path and anything a network peer controls.

writes: the boundary note.

## Step 2

Check the weakness classes: injection (SQL, shell, template, path traversal), authentication and authorization, secret handling and constant-time comparison, deserialization and unsafe parsers, TLS and certificate verification, random-number quality, timeouts and resource bounds, the dependency and supply-chain posture (lockfile, scanner in CI, pinned actions, provenance), and, where the change reaches an LLM or agent tool surface, untrusted content that can steer a tool call.

writes: the findings.

## Step 3

For each finding name the weakness class and the control the fix restores, then give the concrete remediation: the file and lines, the diff or config change, its blast radius, how to reverse it and the test that proves it. Mark it critical for an exploit path, high for a plausible attack path, medium for a missing defense-in-depth layer, and low for hygiene.

writes: the axis report.
