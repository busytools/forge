---
name: forge-makefile-review
description: "Reviews a Makefile or build recipe for correctness and portability - phony targets, shell portability, quoting, prerequisites and parallel safety. Use when a diff changes a Makefile or build script. Not for shell script review (forge-shell-review), not for CI workflow review (the CI reviewer)."
---

# forge-makefile-review

Not for forge-shell-review, the CI reviewer.

Board: the axis result.

## Step 1

Read the targets and their prerequisites.

writes: the target list.

## Step 2

Check phony, tab, quoting, portability and parallel safety.

writes: the findings.

## Step 3

Return each with the platform it breaks on.

writes: the axis report.
