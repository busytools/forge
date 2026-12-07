---
name: forge-test-review
description: "Reads a change's tests against its acceptance criteria - coverage of each criterion, the failure each test would catch, and the tests that only assert the implementation. Use when the user says review the tests or test gaps, or when a diff's tests need a verdict. Not for running the tests (the build), not for mutation analysis (forge-mutation-testing)."
---

# forge-test-review

Not for the build, forge-mutation-testing.

Board: the axis result and the ledger.

## Step 1

Map each acceptance criterion to a test.

writes: the map.

## Step 2

Find the untested branch and the vacuous assertion.

writes: the gaps.

## Step 3

Return each missing test with the failure it catches.

writes: the axis report.
