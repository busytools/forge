---
name: forge-unified-review
description: "Runs a multi-domain review in one pass - code, architecture, tests and security - for a project whose shape does not fit the forge families. Use when the user asks for a full or unified review of a foreign codebase. Not for a forge cut (forge-review composes the axes), not for one axis (the individual review skills)."
---

# forge-unified-review

Not for forge-review, the individual review skills.

Board: the composition's report on the row.

## Step 1

Read the change's domains and pick the axes.

writes: the axis list.

## Step 2

Run each axis in a fresh subagent, in parallel.

writes: the axis reports.

## Step 3

Merge to one ranked list with duplicates removed.

writes: the unified report.
