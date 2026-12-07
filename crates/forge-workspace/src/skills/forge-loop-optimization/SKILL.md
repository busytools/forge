---
name: forge-loop-optimization
description: "Decides how a hot loop is optimized - profile first, leave loop-invariant motion, strength reduction and unrolling to the compiler, fix aliasing and loop shape before reaching for intrinsics, and validate every speedup on production data. Use when a change touches a hot loop, when a review sees a hand-unrolled loop, or when the user says optimize the loop. Not for the complexity review itself (forge-performance-review), not for a live profile, which is a measurement."
---

# forge-loop-optimization

Not for the complexity review itself (forge-performance-review), not for a live profile, which is a measurement.

Board: none.

## Step 1

Require a profile that proves the loop is hot; without one, stop.

writes: the profile evidence.

## Step 2

Classify each transform as the compiler's or worth doing by hand, with the reason.

writes: the decision table.

## Step 3

For a hand transform, fix aliasing and loop shape first and read the optimizer report.

writes: the optimizer report.

## Step 4

Validate the claimed speedup on production-distribution data.

writes: the measured delta.
