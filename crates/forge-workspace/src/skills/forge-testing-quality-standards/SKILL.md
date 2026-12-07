---
name: forge-testing-quality-standards
description: "States the test-quality bar - a test names the behaviour, fails for the right reason, covers the mutation that matters, and does not assert the implementation - and checks a suite against it. Use this skill whenever tests are written, changed or reviewed, or a suite's value is in question; invoke it before judging a test suite. Not for mutation campaigns (forge-mutation-testing), not for acceptance mapping alone (forge-test-review)."
---

# forge-testing-quality-standards

Not for mutation campaigns (forge-mutation-testing), not for acceptance mapping alone (forge-test-review).

Board: the review test axis's result.

## Step 1

Read the suite's tests and the behaviours they claim; name the invariant each test guards and whether a property-based test would cover its input space better.

writes: the claim list.

## Step 2

Check each test fails for the right reason and covers a real branch: break the behaviour and watch it go red, and check determinism - no clock, order, network or seed dependence - against the anti-patterns: private internals, over-mocking, missing assertions, shared mutable state and a snapshot of non-deterministic output.

writes: the findings.

## Step 3

Return the missing or weak tests with the failure each would miss; a coverage percentage is not the bar, and a test that pins a constraint the domain never required is deleted rather than strengthened.

writes: the axis report.
