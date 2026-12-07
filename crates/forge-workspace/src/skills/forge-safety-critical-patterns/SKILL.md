---
name: forge-safety-critical-patterns
description: "Applies the NASA Power of 10 to code that must be verifiable - bounded loops, no recursion, checked returns, small functions - with a finding per violated rule. Use when the user says safety critical or high reliability, or when a diff touches financial or medical logic. Not for general security (forge-harden), not for the default code lens."
---

# forge-safety-critical-patterns

Not for forge-harden, the default code lens.

Board: the axis result.

## Step 1

Read the code against the ten rules.

writes: the rule table.

## Step 2

Mark each violation with its line and consequence.

writes: the findings.

## Step 3

Return the remediation per rule.

writes: the axis report.
