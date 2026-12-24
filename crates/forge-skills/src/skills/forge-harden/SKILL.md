---
name: forge-harden
description: "Hardens a change against the OWASP and CWE classes with a concrete remediation per finding. Use when the user says harden or security audit, or when a diff adds an entry point, a credential path or a parser. Not for the security reviewer's attack-path lens, which is the default; this axis is the remediation pass."
---

# forge-harden

Not for the security reviewer agent.

Board: the axis result and the ledger.

## Step 1

Read the change's untrusted inputs and trust boundaries: an entry point, a parser, a credential path, a subprocess, a file path and anything a network peer controls. Read the threat model before calling anything a finding: forge is built for one trusted user driving their own machine, where state is unencrypted and machine-local, credentials come from the user's own Claude config directory, and sessions are not sandboxed from each other. Those assumptions bound what forge claims - do not report them as findings, and do not let them discount a concrete defect within them or a change that widens them.

writes: the boundary note and the threat-model carve-out.

## Step 2

Check the weakness classes: injection (SQL, shell, template, path traversal), XXE in XML parsing, NoSQL injection, authentication and authorization, secret handling and constant-time comparison, weak cryptographic algorithms or randomness, deserialization and unsafe parsers, XSS (reflected, stored, DOM-based), TLS and certificate verification, timeouts and resource bounds, sensitive-data logging or storage, the dependency and supply-chain posture (lockfile, scanner in CI, pinned actions, provenance), and, where the change reaches an LLM or agent tool surface, untrusted content that can steer a tool call.

writes: the findings.

## Step 3

Filter before reporting. Review **new code only**, and keep only findings you are **more than 80% confident** are real defects with a concrete path. Non-finding boundary - drop these: Denial of Service and resource-exhaustion attacks, secrets or credentials already secured on disk, rate-limiting or service-overload concerns, memory-safety issues in a memory-safe language, test-only files, outdated third-party libraries (managed separately), log spoofing, SSRF that controls only a path and not host or protocol, regex injection or regex DoS, AI-prompt content injection, insecure documentation, a missing audit log, and a bare lack of hardening measures where no concrete vulnerability exists. Theoretical race conditions and timing attacks are non-findings unless concretely problematic.

writes: the filtered findings and the dropped items.

## Step 4

For each remaining finding name the weakness class and the control the fix restores, then give the concrete remediation: the file and lines, the diff or config change, its blast radius, how to reverse it and the test that proves it. Mark it critical for an exploit path, high for a plausible attack path, medium for a missing defense-in-depth layer, and low for hygiene.

writes: the axis report.
