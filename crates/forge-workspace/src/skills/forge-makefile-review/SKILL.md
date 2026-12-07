---
name: forge-makefile-review
description: "Reviews a Makefile or build recipe for correctness and portability - phony targets, shell portability, quoting, prerequisites and parallel safety. Use when a diff changes a Makefile or build script. Not for shell script review (forge-shell-review), not for CI workflow review (the CI reviewer)."
---

# forge-makefile-review

Not for forge-shell-review, the CI reviewer.

Board: the axis result.

The makefile reviewer agent is the default; this skill is the axis body it falls back to.

## Step 1

Read the targets, their prerequisites and the include chain. Dump the effective make database and confirm every included file exists, no rule is circular, and no target collides with a file of its name.

writes: the target list.

## Step 2

Check phony declarations, tab versus spaces, quoting and expansion, variable defaults before a destructive use, idempotence, delete-on-error, prerequisite completeness and parallel safety on shared paths.

writes: the findings.

## Step 3

Check the shell the recipes run under: the configured shell and its flags, pipefail, GNU-only directives and functions, and BSD versus GNU tool flags. Name the make implementation and the platform each breaks on.

writes: the portability note.

## Step 4

Check duplication and completeness: repeated recipes a pattern rule or a define would carry, and the standard targets a project of this shape should expose - help, format, lint, test, build, clean, release.

writes: the axis report.
