---
name: forge-loop-optimization
description: "Decides how a hot loop is optimized - profile first, leave loop-invariant motion, strength reduction and unrolling to the compiler, fix aliasing and loop shape before reaching for intrinsics, and validate every speedup on production data. Use when a change touches a hot loop, when a review sees a hand-unrolled loop, or when the user says optimize the loop. Not for the complexity review itself (forge-performance-reviewer), not for a live profile, which is a measurement."
---

# forge-loop-optimization

Not for the complexity review itself (forge-performance-reviewer), not for a live profile, which is a measurement.

Board: none.

## Step 1

Require a profile that proves the loop is hot; without one, stop.

writes: the profile evidence.

## Step 2

Classify each transform as the compiler's or worth doing by hand, with the reason: leave invariant motion, strength reduction and unrolling to the compiler, since manual unrolling can defeat the vectorizer. The transforms that still pay are explicit SIMD on a loop the compiler misses, fusion under a register and cache guard, and multi-accumulator unrolling for a floating-point reduction chain.

writes: the decision table.

## Step 3

For a hand transform, fix aliasing and loop shape first and read the optimizer report; confirm the vector code is actually emitted and executed rather than inferring it from source. A branch-elimination rewrite is a separate lever: apply it only to a branch whose outcome is unpredictable, and only after measuring the production selectivity range.

writes: the optimizer report.

## Step 4

Validate the claimed speedup on production-distribution data; a synthetic or reused input can invert the result, so a speedup without a representative measurement is not a claim.

writes: the measured delta.
