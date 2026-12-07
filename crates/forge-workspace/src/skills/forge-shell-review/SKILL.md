---
name: forge-shell-review
description: "Reviews shell and Nix scripts for quoting, set -e and pipeline semantics, traps, portability and destructive-command guards. Use this skill whenever a diff changes a shell, bash or Nix script; invoke it before reading such a diff. Not for Makefile review (forge-makefile-review), not for CI workflow files (the CI reviewer)."
---

# forge-shell-review

Not for forge-makefile-review, the CI reviewer.

Board: the axis result.

The shell reviewer agent is the default; this skill is the axis body it falls back to.

## Step 1

Read the script's data flow and quoting: an unquoted expansion that splits or globs, "$@" against $*, an array used as a scalar, a path with a space, and a variable used in a test without quotes.

writes: the flow note.

## Step 2

Check failure propagation: a pipeline's exit status without pipefail or PIPESTATUS, a command whose failure set -e ignores in a condition or an && or || list, a subshell whose exit code is lost, and a trap that cleans up on every exit path.

writes: the finding list.

## Step 3

Check portability and safety: Bashisms in a sh script, zsh word-splitting differences, GNU versus BSD tool flags, echo escape handling, a predictable temp file, an unguarded cd, and a destructive command on a variable that can expand empty or wide.

writes: the portability note.

## Step 4

Check structure - a library distinct from an executable, a main call and a guard variable, a source path resolved from the script's own location, and a dependency check before the work - then return each finding with the shell and platform that exposes it.

writes: the axis report.
