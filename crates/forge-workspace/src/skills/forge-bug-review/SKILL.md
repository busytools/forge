---
name: forge-bug-review
description: "Hunts bugs with an evidence trail - reproduces, captures the failure path, and returns each finding with the input that triggers it. Use when the user says hunt bugs or find the bug, or when a diff touches state or error paths where the default lens is not enough. Not for root-causing a known bug (forge-systematic-debugging), not for the general code lens (the default code reviewer)."
---

# forge-bug-review

Not for forge-systematic-debugging, the default code lens.

Board: the axis result in the ledger.

## Step 1

Read the changed paths and the failure surfaces.

writes: the hunt list.

## Step 2

Construct the triggering input or state and prove it.

writes: the repro evidence.

## Step 3

Return ranked findings, each with its failure scenario.

writes: the axis report.
