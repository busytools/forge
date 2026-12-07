---
name: forge-verification-before-completion
description: "Use this skill before ANY claim that work is done, is fixed or passes, and before any commit, hand-over or PR: it runs the commands, reads their output, and only then states the result, with the evidence on the row and the System One claim-check where a claim is load-bearing. Not for the review axes (forge-review), not for watching CI (the owner of the push does that)."
---

# forge-verification-before-completion

Not for the review axes (forge-review), not for watching CI (the owner of the push does that).

Board: the completion evidence on the row.

## Step 1

List the claims the work will make and the full, fresh command that proves each - the project's test command, not one file's, and a fresh run, not a previous one.

writes: the claim list.

## Step 2

Run each command and read its full output, its exit code and its failure count; a green exit is not the verdict, and a partial check proves nothing.

writes: the outputs.

## Step 3

State the result from the output and caveat what was not measured. A bug fix is proven by the original symptom's test; a regression test by the red-green cycle, reverting the fix and watching it fail; a requirement by a line-by-line check against the plan; a subagent's success report by its diff. No should, probably or seems before the command has run.

writes: the hand-over evidence.
