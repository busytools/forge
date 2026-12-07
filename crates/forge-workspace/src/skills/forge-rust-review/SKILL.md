---
name: forge-rust-review
description: "Reviews Rust in one pass for unsafe, ownership and dependency risk, with a failure scenario per finding and the fix direction. Use when the family has no split Rust agent or when a small diff needs one Rust read. Not for the three Rust family agents, which are the default; this is their single-axis fallback."
---

# forge-rust-review

Not for the Rust family agents.

Board: the axis result.

## Step 1

Read unsafe blocks, FFI and dependency changes.

writes: the risk list.

## Step 2

Check ownership, lifetimes and panic paths.

writes: the findings.

## Step 3

Return each with the failure scenario.

writes: the axis report.
