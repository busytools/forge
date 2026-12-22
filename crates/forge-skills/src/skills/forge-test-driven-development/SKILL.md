---
name: forge-test-driven-development
description: "Writes the failing test first where a test earns its place - one test per behaviour a plausible production change would break - watches it fail, implements, watches it pass, then refactors, with the test evidence on the row and CI as the full gate. Use this skill whenever the user says TDD or write the test first, or a feature or bugfix needs proof before code; invoke it before writing the implementation. Not for cleaning up an existing suite's tests (forge-test-cleanup), not for characterization tests in a refactor (forge-build's refactor track), not for the review gate (forge-review)."
---

# forge-test-driven-development

Not for cleaning up an existing suite's tests (forge-test-cleanup), not for characterization tests in a refactor (forge-build's refactor track), not for the review gate (forge-review).

Board: the row's test evidence.

## When a test earns its place

A test earns its place only when you can name the production change that would break it: "this catches <the change someone would actually make>". No sentence, no test. One test per behaviour or decision, never one per config item, field, getter, method or acceptance criterion - a decoder test asserts the decoded meaning of a legal value, or round-trips it; it does not assert every item in the config file it decodes, and never adds a test for a new config item merely because the item now exists.

- No change detectors: not exact error punctuation, key order, verbatim tool descriptions or prose, arbitrary counts, snapshot-only fixtures, or pinned internal lists. Assert the structured value or variant and the semantic fact.
- A literal source-text pin is not a behaviour test: run the script, feed the input, assert the structured outcome. Structural guard scans stay only where runtime cannot reach.
- Test at the cheapest layer that can assert the behaviour; do not re-prove the same rule at a second layer.
- Do not test trivial code (getters, setters, constants, object literals the test itself constructs and then asserts on, test-only helpers) or impossible combinations no writer produces. Tests use production types; no test-only methods on production types.
- Check only the boundaries the code actually distinguishes: one case per real branch (empty, zero, maximum, duplicate, error), not every combination.
- Assert a relation where legitimate change can move a number (an invariant, or a delta around the action), and assert the presence of the specific expected output, never the absence of the unwanted one. A fixture names the mistake it catches and needs at least two actors or inputs (concurrent for a race) to test an aggregate, race, fallback or traversal.
- Each test names one failure; when it fails the cause is obvious. Prefer real objects to mocks; no logic in tests; a little duplication in tests is fine.
- Every test is a cost: keep the count small but fully covered. A review finding gets a test only if the defect can recur; tests accumulating on the cut's own scaffolding are pruned rather than grown. There is no test for an unreachable branch - delete the guard. Before asking for coverage, ask which mutation the new test kills; a killed mutant is not permission to write more tests; a vacuous test (one that cannot fail or asserts nothing) is removed, not kept as redundancy; prefer changing the guard over contorting a test, and never assert how many times a call site ran.
- Mutation verifies a test you already decided to keep; a kill is not evidence the test should exist.
- When sibling tests repeat across paths, components, inputs or layers, fold them into one table or one shared runner with a row per case and a per-case failure message naming the case, rather than copying the suite per component.
- A merge carries every assertion and its failure message into the survivor: a merge that drops an assertion is a deletion, not a merge.
- Time-dependent assertions use a fixed or synthetic clock, or assert the recorded timestamp; never a wall-clock window.
- The exception stays: a throwaway prototype, generated code or a configuration value needs no test, and where the test shape is not obvious (an exploratory refactor) an integration or characterization test suffices.

## Step 1

When a test earns its place, write the failing test that states the change - one behavior, a name that describes it, asserted on real behavior rather than a mock. Name the production change that would make it fail and derive the expected value by hand, not with the code under test; a helper only tests use lives in test utilities. Run it and capture the failure: the red must be the missing behavior, not a typo or an import error, and a test that passes before the change is a finding about the test. Code written before the test is deleted, not kept as reference. When no test earns its place, skip this step, implement directly in Step 2, and run the project's test command in Step 3.

writes: the failing test and its output, when one earns its place.

## Step 2

Implement the smallest change that passes; no extra features and no drive-by refactor.

writes: the implementation.

## Step 3

Run the new test where one was written, then the project's test command for the crate, not the full local gate where CI exists; capture the pass, confirm the output is clean, and name every failure you saw, including one you did not cause.

writes: the passing output.

## Step 4

Refactor with the suite green and no new behavior; record the evidence on the row. The exception is the one in When a test earns its place: a throwaway prototype, generated code or a configuration value needs no test, and an exploratory refactor may be proven by an integration or characterization test.

writes: the evidence block.
