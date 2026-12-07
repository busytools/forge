---
name: forge-performance-review
description: "Finds time and space complexity hotspots statically - loop nests, repeated scans, allocation in a hot path - and returns the complexity class with a location. Use when a diff grows a hot path or the user asks why it is slow. Not for live profiling, which is a measurement, not for the general quality axis (forge-code-refinement)."
---

# forge-performance-review

Not for live profiling, forge-code-refinement.

Board: the axis result.

## Step 1

Read the changed hot paths and their input sizes.

writes: the hot list.

## Step 2

Classify each candidate's time and space.

writes: the complexity notes.

## Step 3

Return each finding with the expected improvement.

writes: the axis report.
