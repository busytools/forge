---
name: forge-tiered-audit
description: "Audits a codebase in three tiers - git history, targeted scans, then a full review - and reports each tier's findings with its evidence. Use when the user asks for an audit or sweep of a codebase, or when the orchestrator schedules one. Not for a single change's review (forge-review), not for an incident (forge-incident-triage)."
---

# forge-tiered-audit

Not for forge-review, forge-incident-triage.

Board: the audit row and its findings.

## Step 1

Tier one: read the history and the hotspots.

writes: the history findings.

## Step 2

Tier two: run the targeted scans the history implies.

writes: the scan findings.

## Step 3

Tier three: review the surviving surface in full.

writes: the review findings.

## Step 4

Report by tier with evidence and file each actionable finding.

writes: the audit report.
