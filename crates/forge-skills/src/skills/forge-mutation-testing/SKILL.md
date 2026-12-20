---
name: forge-mutation-testing
description: "Runs a mutation campaign at the reviewed SHA - configures the tool, analyzes survivors, screens equivalent mutants, and reports the tests that fail to kill. Use when the user says mutation testing or surviving mutants, or when the review wants a test-strength pass. Not for test coverage alone (forge-test-reviewer), not for a full review round (forge-review)."
---

# forge-mutation-testing

Not for forge-test-reviewer, forge-review.

Board: the ledger records the mutation pass and its survivors.

## Step 1

Configure the campaign for the changed crates at the reviewed SHA.

writes: the campaign config.

## Step 2

Run it in a detached throwaway worktree.

writes: the survivor list.

## Step 3

Screen survivors for equivalence and report the real gaps; prove equivalence from the types and control flow, never from a missing test, and keep an unresolved survivor as a gap. A timeout or an error is inconclusive, not a kill, and a skipped mutant is not a pass. Weigh each gap by what the mutated code does, not by the mutation operator's severity. Mutation verifies a test you already decided to keep; a kill is not evidence the test should exist, and do not add tests for a mutant whose mutated behaviour no plausible production change could produce.

writes: the gap list in the ledger.
