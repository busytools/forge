---
name: forge-test-driven-development
description: "Writes the failing test first, watches it fail, implements, watches it pass, then refactors - with the test evidence on the row and CI as the full gate. Use when the user says TDD, write the test first, or when a feature or bugfix needs proof before code. Not for characterization tests in a refactor (forge-build's refactor track), not for the review gate (forge-review)."
---

# forge-test-driven-development

Not for characterization tests in a refactor (forge-build's refactor track), not for the review gate (forge-review).

Board: the row's test evidence.

## Step 1

Write the failing test that states the change; run it and capture the failure.

writes: the failing test and its output.

## Step 2

Implement the smallest change that passes.

writes: the implementation.

## Step 3

Run the test and the targeted suite; capture the pass.

writes: the passing output.

## Step 4

Refactor with the suite green; record the evidence on the row.

writes: the evidence block.
