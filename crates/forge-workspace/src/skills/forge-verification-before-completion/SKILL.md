---
name: forge-verification-before-completion
description: "Verifies before claiming done - runs the commands, reads their output, and only then states the result, with the evidence on the row and the System One claim-check where a claim is load-bearing. Use before a commit, a hand-over, a PR or any done claim. Not for the review axes (forge-review), not for watching CI (the owner of the push does that)."
---

# forge-verification-before-completion

Not for the review axes (forge-review), not for watching CI (the owner of the push does that).

Board: the completion evidence on the row.

## Step 1

List the claims the work will make and the command that proves each.

writes: the claim list.

## Step 2

Run each command and read its output; a green exit is not the verdict.

writes: the outputs.

## Step 3

State the result from the output and caveat what was not measured.

writes: the hand-over evidence.
