---
name: forge-performance-review
description: "Finds time and space complexity hotspots statically - loop nests, repeated scans, allocation in a hot path - and returns the complexity class with a location. Use when a diff grows a hot path or the user asks why it is slow. Not for live profiling, which is a measurement, not for the general quality axis (forge-code-refinement)."
---

# forge-performance-review

Not for live profiling, forge-code-refinement.

Board: the axis result.

The performance reviewer agent is the default; this skill is the axis body it falls back to.

## Step 1

Read the changed hot paths and the input sizes their callers pass. State the size you assume when none is given.

writes: the hot list.

## Step 2

Classify each candidate's time and space as written and as it would be with the likely fix: a scan of the same collection inside a loop over it, a membership test against a list, a sort or compile inside a loop, string concatenation across iterations, recursion with repeated work, a list materialized into a reducer, and a per-iteration allocation or copy.

writes: the complexity notes.

## Step 3

Check the manual lenses: a collection filled from an external source and never capped, derived data recomputed on a hot path whose inputs rarely change, serial blocking calls over an unbounded set, and I/O inside a per-item loop.

writes: the lens findings.

## Step 4

Sample the top findings against their callers: a hotspot whose caller short-circuits or passes a bounded size is not a finding. Return each survivor with the complexity as written, the complexity of the fix, the input size where it bites and the expected improvement. A finding with no triggering size is dropped.

writes: the axis report.
