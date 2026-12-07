---
name: forge-test-review
description: "Reads a change's tests against its acceptance criteria - coverage of each criterion, the failure each test would catch, and the tests that only assert the implementation. Use when the user says review the tests or test gaps, or when a diff's tests need a verdict. Not for running the tests (the build), not for mutation analysis (forge-mutation-testing)."
---

# forge-test-review

Not for the build, forge-mutation-testing.

Board: the axis result and the ledger.

The test reviewer agent is the default; this skill is the axis body it falls back to.

## Step 1

Map each acceptance criterion to a test. Run the project's coverage tool where it exists and read the changed files' uncovered lines against the critical paths. Name the criterion with no test, the test with no criterion, and the branch the suite never enters.

writes: the map.

## Step 2

Read the tests for quality: a Given/When/Then shape a reader can follow, an assertion specific enough to fail for the right reason, and the anti-patterns - a fixed sleep, a mock of an internal, repeated setup a fixture would carry, and an order dependency.

writes: the quality findings.

## Step 3

Check for test tampering: a skipped or deleted test that encoded an invariant, an assertion weakened from specific to broad, and an expectation changed to match a broken implementation. Flag any of these as blocking and present preserve, layer and revise to the user rather than choosing.

writes: the tampering findings.

## Step 4

Return each missing or weak test with the failure it would catch, and the remediation in priority order.

writes: the axis report.
