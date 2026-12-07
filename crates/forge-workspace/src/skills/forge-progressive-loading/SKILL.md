---
name: forge-progressive-loading
description: "Splits a long procedure into a hub and reference files - the hub names the decision and the files, each reference carries one job, and the workflow loads only what the step needs. Use when a skill approaches the 500-line bound or a document grows past one read. Not for rewriting the content (forge-skill-authoring), not for the portfolio audit (forge-skill-portfolio-review)."
---

# forge-progressive-loading

Not for rewriting the content (forge-skill-authoring), not for the portfolio audit (forge-skill-portfolio-review).

Board: none.

## Step 1

Find the seams: the steps reached only conditionally, and the reference each would move to. One reference carries one job, stands alone, and names the context that fires it.

writes: the split plan.

## Step 2

Write the hub with the decision, the file names, the exit criteria and the budget: estimate each reference's size and load it only when its step is in play and the context has headroom.

writes: the hub.

## Step 3

Move each conditional body to its reference file, and check every context path has its reference - a path with none is a dead end.

writes: the reference files.

## Step 4

Check the hub alone is actionable, then drop a reference from the working set once its step ends.

writes: the loaded-path check.
