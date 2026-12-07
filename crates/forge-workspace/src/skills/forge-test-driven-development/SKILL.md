---
name: forge-test-driven-development
description: "Writes the failing test first, watches it fail, implements, watches it pass, then refactors - with the test evidence on the row and CI as the full gate. Use this skill whenever the user says TDD or write the test first, or a feature or bugfix needs proof before code; invoke it before writing the implementation. Not for characterization tests in a refactor (forge-build's refactor track), not for the review gate (forge-review)."
---

# forge-test-driven-development

Not for characterization tests in a refactor (forge-build's refactor track), not for the review gate (forge-review).

Board: the row's test evidence.

## Step 1

Write the failing test that states the change - one behavior, a name that describes it, asserted on real behavior rather than a mock. Name the production change that would make it fail and derive the expected value by hand, not with the code under test; a helper only tests use lives in test utilities. Run it and capture the failure: the red must be the missing behavior, not a typo or an import error, and a test that passes before the change is a finding about the test. Code written before the test is deleted, not kept as reference.

writes: the failing test and its output.

## Step 2

Implement the smallest change that passes; no extra features and no drive-by refactor.

writes: the implementation.

## Step 3

Run the test and the project's test command for the crate, not the full local gate where CI exists; capture the pass, confirm the output is clean, and name every failure you saw, including one you did not cause.

writes: the passing output.

## Step 4

Refactor with the suite green and no new behavior; record the evidence on the row. A throwaway prototype, generated code or a configuration file is the only exception, and the user grants it.

writes: the evidence block.
