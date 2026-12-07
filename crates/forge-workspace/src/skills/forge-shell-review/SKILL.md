---
name: forge-shell-review
description: "Reviews shell and Nix scripts for quoting, set -e and pipeline semantics, traps, portability and destructive-command guards. Use when a diff changes a shell script. Not for Makefile review (forge-makefile-review), not for CI workflow files (the CI reviewer)."
---

# forge-shell-review

Not for forge-makefile-review, the CI reviewer.

Board: the axis result.

## Step 1

Read the script's data flow and quoting.

writes: the flow note.

## Step 2

Check set -e, pipelines, traps and temp files.

writes: the findings.

## Step 3

Return each with the shell that exposes it.

writes: the axis report.
