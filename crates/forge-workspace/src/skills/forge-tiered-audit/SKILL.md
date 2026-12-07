---
name: forge-tiered-audit
description: "Audits a codebase in three tiers - git history, targeted scans, then a full review - and reports each tier's findings with its evidence. Use when the user asks for an audit or sweep of a codebase, or when the orchestrator schedules one. Not for a single change's review (forge-review), not for an incident (forge-incident-triage)."
---

# forge-tiered-audit

Not for forge-review, forge-incident-triage.

Board: the audit row and its findings.

## Step 1

Tier one, git history: read the range's churn, fix-on-fix subjects, per-commit size and new-file clusters. Flag a module with three or more changed files where one changed twice, any commit over 200 changed lines, and a module with five or more new files. No flag means the audit ends here.

writes: the history findings.

## Step 2

Tier two, targeted: for each flagged area, read the source and check patterns and anti-patterns, test coverage, documentation currency and architectural fit. One area at a time, so the readings do not blur. Escalate only when a finding crosses areas, is structural, or three or more critical findings land in one area.

writes: the scan findings.

## Step 3

Tier three, full: the user's explicit approval first. Run one area per pass or per thread, not a parallel fan-out, and carry every tier's evidence into the report.

writes: the review findings.

## Step 4

Report by tier with evidence and file each actionable finding.

writes: the audit report.
