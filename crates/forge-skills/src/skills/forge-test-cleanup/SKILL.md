---
name: forge-test-cleanup
description: "Surveys a project's existing tests against the test bar, classifies each existing test KEEP, MERGE, REWRITE or TRIM, records the behaviour gaps to ADD, and applies the cleanup in behaviour-safe batches while keeping behaviour coverage. Use when the user asks to clean up, trim, audit or consolidate an existing test suite, or when tests have grown past the behaviour they pin. Not for writing a new feature's tests (forge-test-driven-development), not for reviewing one diff's tests (forge-test-reviewer), not for mutation campaigns (forge-mutation-testing)."
---

# forge-test-cleanup

Not for writing a new feature's tests (forge-test-driven-development), not for reviewing one diff's tests (forge-test-reviewer), not for mutation campaigns (forge-mutation-testing).

Board: the cleanup ledger - before and after counts, verdicts and the behaviour-coverage proof - in the project's reports directory where it has one (else ask the user where the project keeps reports), and on the row when run in a cut.

## Step 1

Read the project's test commands, its guidance (CLAUDE.md, project skills) and the test bar in forge-test-driven-development. Read the project's memory directory, where it keeps one, for test rules and flag any that contradict the bar. Fix the scope: which suites and layers are in, and what is left alone (the project's recorded wire baselines, structural guard scans where runtime cannot reach, and golden fixtures whose tests assert behaviour rather than only an exact snapshot).

writes: the scope note.

## Step 2

Inventory and state the denominators: test files, test lines and cases per area and language, the test-to-production ratio, the largest files, and each layer (unit, integration, end to end, client). The inventory is read, never edited.

writes: the inventory table.

## Step 3

Classify every existing test or test group with the decision rules below, one verdict and one sentence each, and record behaviour gaps under ADD:

- KEEP - names a behaviour a plausible production change would break, and no other test at the same or a cheaper layer already pins it.
- MERGE - several tests assert one property (per-field config decode, per-input permutations, duplicates across layers): collapse into one meaning-level test at the cheapest layer and name the surviving test.
- REWRITE - a literal source-text pin with no runtime check behind it (except a structural guard scan where runtime cannot reach), a snapshot-only test, an exact-string change detector, a tautological test that restates its own input or only proves a type compiles, a pinned internal list: replace with the behavioural test (run the script, feed the input, assert the structured outcome), or drop it when there is no behaviour under it.
- TRIM - trivial code, a test-only helper, an impossible combination, an intermediate state that existed only during the change, a constant assertion or an assertion on an object literal the test itself constructs.
- ADD - a behaviour gap met while walking (concurrency, lifecycle, real scripts, recovery paths): record it first, and add it only where the bar's question - which production change would break it - has an answer and the risk is real.

A test whose only defence is that it might catch something is not KEEP; a deletion that leaves behaviour uncovered is not TRIM. A vacuous test - one that cannot fail or asserts nothing - is removed, not kept as redundancy.

writes: the verdict table.

## Step 4

Plan the batches by area: the exact test names, the expected test count delta, the surviving test that keeps each removed behaviour covered (or "none - guards no behaviour" for a test that guards none), the batch count, and the gaps found. Present the plan, with its batch count and expected test-count delta, to the user - or, when run in a cut, record it in the row's detail and wait on the row's user gate where it has one - before applying it whenever a batch deletes or merges any test or the plan has more than one batch.

writes: the batch plan.

## Step 5

Apply one batch at a time. Run the project's test command before and after; a removal of a test that guards a behaviour is allowed only when the behaviour is covered by a surviving or rewritten test, proven by a targeted break-and-watch-red or a mutation spot-check; a test that guards none (any TRIM test - a vacuous test, trivial code, a test-only helper, an impossible combination, an intermediate state that existed only during the change, a constant assertion or an assertion on an object literal the test itself constructs - or a REWRITE dropped for having no behaviour) is removed without a coverage proof and the plan and report record "none - guards no behaviour" for it. Never trim on a raw count, never rewrite a test to match broken behaviour, and never edit product code except to remove a test-only seam the bar forbids (tests use production types; no test-only methods on production types). Stop and report when a test thought low-value turns out to guard a real incident; keep the incident knowledge and compress the assertions. Commit per batch in the project's commit conventions, signing where the project or the user requires it, and do not push unless the project's conventions or the user say so.

writes: the applied batches with their before and after test output.

## Step 6

Report before and after counts (files, lines, cases), the verdicts, the behaviour coverage kept with the proof per removal (or "none - guards no behaviour"), the gaps added and deferred, the contradicting memory notes, and what was left alone. Write the report to the project's reports directory where it has one (else the user's answer for where reports belong) and put the same ledger on the row when run in a cut.

writes: the cleanup report.
