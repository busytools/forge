---
name: forge-bug-review
description: "Hunts bugs with an evidence trail - reproduces, captures the failure path, and returns each finding with the input that triggers it. Use when the user says hunt bugs or find the bug, or when a diff touches state or error paths where the default lens is not enough. Not for root-causing a known bug (forge-systematic-debugging), not for the general code lens (the default code reviewer)."
---

# forge-bug-review

Not for forge-systematic-debugging, the default code lens.

Board: the axis result in the ledger.

The default code lens is the first read; this axis is the deeper hunt when a change touches state, concurrency or error paths.

## Step 1

Read the changed paths and the failure surfaces. Name the defect classes each change can introduce: logic and boundary errors, API misuse, concurrency and ordering, resource leaks, validation gaps, and error paths that swallow or mislabel a failure. Run the static analyzers the project already owns over the change and keep every finding you can reproduce.

writes: the hunt list.

## Step 2

For each candidate construct the triggering input, state or interleaving and prove it: a failing test, a minimal reproduction or a traced path through the code. A candidate with no reproduction is a suspicion and does not enter the report.

writes: the repro evidence.

## Step 3

Classify each defect by severity - critical, high, medium, low - and return it ranked, with the input that triggers it, the impact and the root-cause class.

writes: the axis report.
