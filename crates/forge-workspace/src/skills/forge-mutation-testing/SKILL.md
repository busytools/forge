---
name: forge-mutation-testing
description: "Runs a mutation campaign at the reviewed SHA - configures the tool, analyzes survivors, screens equivalent mutants, and reports the tests that fail to kill. Use when the user says mutation testing or surviving mutants, or when the review wants a test-strength pass. Not for test coverage alone (forge-test-review), not for a full review round (forge-review)."
---

# forge-mutation-testing

Not for forge-test-review, forge-review.

Board: the ledger records the mutation pass and its survivors.

## Step 1

Configure the campaign for the changed crates at the reviewed SHA.

writes: the campaign config.

## Step 2

Run it in a detached throwaway worktree.

writes: the survivor list.

## Step 3

Screen survivors for equivalence and report the real gaps.

writes: the gap list in the ledger.
