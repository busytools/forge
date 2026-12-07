---
name: forge-testing-quality-standards
description: "States the test-quality bar - a test names the behaviour, fails for the right reason, covers the mutation that matters, and does not assert the implementation - and checks a suite against it. Use when tests are written or reviewed, or when a suite's value is in question. Not for mutation campaigns (forge-mutation-testing), not for acceptance mapping alone (forge-test-review)."
---

# forge-testing-quality-standards

Not for mutation campaigns (forge-mutation-testing), not for acceptance mapping alone (forge-test-review).

Board: the review test axis's result.

## Step 1

Read the suite's tests and the behaviours they claim.

writes: the claim list.

## Step 2

Check each test fails for the right reason and covers a real branch.

writes: the findings.

## Step 3

Return the missing or weak tests with the failure each would miss.

writes: the axis report.
