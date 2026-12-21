---
name: forge-test-cleanup
description: "Surveys a project's existing tests against the test bar, classifies each existing test KEEP, MERGE, REWRITE or TRIM, records the behaviour gaps to ADD, and applies the cleanup in behaviour-safe batches while keeping behaviour coverage. Use when the user asks to clean up, trim, audit or consolidate an existing test suite, or when tests have grown past the behaviour they pin. Not for writing a new feature's tests (forge-test-driven-development), not for reviewing one diff's tests (forge-test-reviewer), not for mutation campaigns (forge-mutation-testing)."
---

# forge-test-cleanup

Not for writing a new feature's tests (forge-test-driven-development), not for reviewing one diff's tests (forge-test-reviewer), not for mutation campaigns (forge-mutation-testing).

A cleanup is a merge campaign: the question per file is which tests assert the same property across paths, components, inputs and layers, not which tests are junk.

Board: the cleanup ledger - before and after counts, verdicts and the behaviour-coverage proof - in the project documents directory `reports/` via forge-document, and on the row when run in a cut.

## Step 1

Read the project's test commands, its guidance (CLAUDE.md, project skills) and the test bar in forge-test-driven-development. Read the project's memory directory, where it keeps one, for test rules and flag any that contradict the bar. Fix the scope: which suites and layers are in, and what is left alone (the project's recorded wire baselines, structural guard scans where runtime cannot reach, and golden fixtures whose tests assert behaviour rather than only an exact snapshot). Leave the structural guard scans where runtime cannot reach: cross-language wire mirrors that read the other side's source, shipped-text and rule pins (CLAUDE.md rule 28 asset byte pins), CSS and book-page mirrors, and compile-time field-completeness, Copy and zeroize pins. Exact user-facing copy (error sentences, ask-card summaries) is behaviour in a project that tests it and stays; only an exact-source-text pin of a project literal, a restated constant, and a derived Default or PartialEq assertion are TRIM or REWRITE. A test whose name claims to check another side but only restates its own literal is REWRITE: make it read the other side, or drop the claim.

writes: the scope note.

## Step 2

Inventory and state the denominators: test files, test lines and cases per area and language, the test-to-production ratio, the largest files, and each layer (unit, integration, end to end, client). The inventory is read, never edited. Run a duplication census over the inventory: name-normalised test-name collisions (strip `batch_`, articles and per-component prefixes), body-similarity pairs above a threshold, shared-helper clusters, per-component scenario-name intersection, and single-vs-batch pairings in files that carry batch tests. Report line and case volume per cluster, not only file totals: the clusters, not the file totals, are what the cleanup targets. On a large suite, fan the read-only audit out to one fresh test reviewer per file-disjoint slice, each reporting the same fields (verdict, cases, lines, survivor, gap).

writes: the inventory table.

## Step 3

Classify every existing test or test group with the decision rules below, one verdict and one sentence each, and record behaviour gaps under ADD:

- KEEP - names a behaviour a plausible production change would break, and no other test at the same or a cheaper layer already pins it.
- MERGE - several tests assert one property (per-field config decode, per-input permutations, duplicates across layers): collapse into one meaning-level test at the cheapest layer and name the surviving test. Carry every assertion and its failure message into the survivor - a merge that drops an assertion is a deletion, not a merge. A table-driven merge keeps one row per case with a per-case failure message naming the case (component, operation or input).
- REWRITE - a literal source-text pin with no runtime check behind it (except a structural guard scan where runtime cannot reach), a snapshot-only test, an exact-string change detector, a tautological test that restates its own input or only proves a type compiles, a pinned internal list: replace with the behavioural test (run the script, feed the input, assert the structured outcome), or drop it when there is no behaviour under it.
- TRIM - trivial code, a test-only helper, an impossible combination, an intermediate state that existed only during the change, a constant assertion or an assertion on an object literal the test itself constructs.
- ADD - a behaviour gap met while walking (concurrency, lifecycle, real scripts, recovery paths): record it first, and add it only where the bar's question - which production change would break it - has an answer and the risk is real.

A test whose only defence is that it might catch something is not KEEP; a deletion that leaves behaviour uncovered is not TRIM. A vacuous test - one that cannot fail or asserts nothing - is removed, not kept as redundancy.

writes: the verdict table.

## Step 4

Plan the batches by area: the exact test names, the expected test count delta, the surviving test that keeps each removed behaviour covered (or "none - guards no behaviour" for a test that guards none), the batch count, and the gaps found. Quantify the plan: exact test names, expected case delta, lines removed, percentage of test lines, the surviving test for every removed behaviour (or "none - guards no behaviour"), the batch count, the gaps found, and a second tier saying what a bigger consolidation would take. Target structural duplication first; a plan that only culls trivial tests is too small. For a MERGE-heavy batch, name the mutation spot-check per merged group kind: one single-path and one batch-path mutation for single-vs-batch merges, one default per config section, one scenario on one component for a shared-runner merge. Present the plan, with its batch count and expected test-count delta, to the user - or, when run in a cut, record it in the row's detail and wait on the row's user gate where it has one - before applying it whenever a batch deletes or merges any test or the plan has more than one batch.

writes: the batch plan.

## Step 5

Apply one batch at a time. Run the project's test command before and after; a removal of a test that guards a behaviour is allowed only when the behaviour is covered by a surviving or rewritten test, proven by a targeted break-and-watch-red or a mutation spot-check; a test that guards none (any TRIM test - a vacuous test, trivial code, a test-only helper, an impossible combination, an intermediate state that existed only during the change, a constant assertion or an assertion on an object literal the test itself constructs - or a REWRITE dropped for having no behaviour) is removed without a coverage proof and the plan and report record "none - guards no behaviour" for it. For a MERGE-heavy batch the spot-check covers each merged group kind (one single-path and one batch-path mutation for single-vs-batch merges, one default per config section, one scenario on one component for a shared-runner merge) and the affected crate's full suite runs before and after. A mutation spot-check backs up the file first, treats a compile error as not a red, reads the `N tests run` count to prove the suite ran, and does not let fail-fast truncate the run; the mutation is reverted before the batch commits. Never trim on a raw count, never rewrite a test to match broken behaviour, and never edit product code except to remove a test-only seam the bar forbids (tests use production types; no test-only methods on production types). Stop and report when a test thought low-value turns out to guard a real incident; keep the incident knowledge and compress the assertions. Commit per batch in the project's commit conventions, signing where the project or the user requires it, and do not push unless the project's conventions or the user say so.

writes: the applied batches with their before and after test output.

## Step 6

Report before and after counts (files, lines, cases), the verdicts, the behaviour coverage kept with the proof per removal (or "none - guards no behaviour"), the gaps added and deferred, the contradicting memory notes, and what was left alone. Write the report to the project documents directory `reports/` via forge-document and put the same ledger on the row when run in a cut. When the run surfaces a gap in this skill, the test bar or another shipped rule, the cleanup closes with a follow-up change to that shipped text in the same thread context after the cleanup cut hands over - the follow-up is the default, never a chat note.

writes: the cleanup report.
