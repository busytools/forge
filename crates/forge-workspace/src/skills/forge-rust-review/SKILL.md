---
name: forge-rust-review
description: "Reviews Rust in one pass for unsafe, ownership and dependency risk, with a failure scenario per finding and the fix direction. Use when the family has no split Rust agent or when a small diff needs one Rust read. Not for the three Rust family agents, which are the default; this is their single-axis fallback."
---

# forge-rust-review

Not for the Rust family agents.

Board: the axis result.

The three Rust family agents are the default; this single pass is the fallback when they are unavailable or the diff is too small to split.

## Step 1

Read unsafe blocks, FFI and dependency changes. For each unsafe block, confirm the SAFETY comment states the invariant, the caller upholds it and the code does. Check transmute and transmute_copy, repr(packed) borrows, static mut, mem::forget, FFI lengths and any unsafe Send or Sync without a proof.

writes: the risk list.

## Step 2

Check ownership, lifetimes and panic paths: a clone where a borrow would do, a lock held across an await, a cancellation-unsafe future, a panic reachable from a request path, and unwrap or expect on external input.

writes: the findings.

## Step 3

Check the correctness idioms: a lossy as cast, exact float equality, a wildcard match arm that defeats an enum, an Into that should be a From, a discarded conversion error, a borrowed String or Vec parameter a slice would serve, stringly-typed flags, a hand-written ordering that could be derived, an error message that loses context, a second validator for a rule already checked, and a silent return that drops a failure.

writes: the idiom findings.

## Step 4

Check the async and test surface: an async function with no await, blocking work inside an async runtime, a spawn for work that is synchronous, an async trait on a synchronous contract, a test that restates the implementation or asserts nothing, and cfg(test) code that leaks into the production build. Check for SQL assembled from strings.

writes: the async and test findings.

## Step 5

Check the dependency posture: advisories against the lockfile, a git dependency without a pinned rev, a build script reaching outside its output directory, and a dependency whose license or maintenance is unclear.

writes: the dependency findings.

## Step 6

Return each finding with the failure scenario and the fix direction.

writes: the axis report.
