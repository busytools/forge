---
name: review-loop
description: Use when a change is ready for review before merge - dispatches forge review agents on the axes the diff needs, drives every finding to zero across all severities, and stops at three rounds. Runs on a pull request branch or a working-tree diff.
argument-hint: "PR number, branch or diff scope; optionally the round number and the previous round's findings"
---

# Review Loop

Review one change with parallel forge agents, fix what they find, and re-review until every severity is zero or the three-round cap is reached. The loop owns the rounds, the fixes, the ledger and the verdict. Each agent owns one axis and reports once.

## Scope and size gate

Review one change: the PR branch or the working-tree diff, plus the originating issue or spec text when one exists.

Read the size before dispatching. Past roughly 400 changed lines or 50 files, stop and recommend a split rather than reviewing: detection falls off well before that, and a review of a diff nobody can hold is a review of its summary.

Carry the previous round's findings as context, never as a checklist. A reviewer that starts from last round's list inherits its blind spots.

## Roster

Dispatch only `forge-*` agents. If an agent type named here is absent from the session's catalogue, stop and report that the release's agents and skill are not installed. Never substitute a general-purpose agent: one that already holds the author's context repeats the author's blind spots.

Each agent's own definition carries its contract. Dispatch it by name and give it that contract's required inputs; do not send every reviewer one template.

## Selection by diff

Choose the base set from the diff's paths.

| Diff | Dispatch | Then |
|---|---|---|
| Rust (`*.rs`) | `forge-rust-soundness-reviewer`, `forge-rust-concurrency-reviewer`, `forge-rust-api-reviewer` | `forge-review-judge` |
| Go (`*.go`, `go.mod`) | `forge-go-errors-reviewer`, `forge-go-concurrency-reviewer`, `forge-go-api-reviewer` | `forge-review-judge` |
| TypeScript / Svelte | `forge-ts-logic-reviewer`, `forge-ts-ui-reviewer` | `forge-review-judge`; add `forge-design-reviewer` when a rendered surface changes and the page can be driven |
| Shell / Nix (`*.sh`, `*.zsh`, `*.bash`, `*.nix`) | `forge-shell-reviewer` | No judge |
| Docs, config, other | `forge-code-reviewer` | No judge; add `forge-claims-auditor` when the body asserts facts |
| A plan, spec or brief | `forge-readiness-reviewer`, `forge-comprehension-reviewer` | No judge |
| A code change with substantial prose (a PR body, a doc page) | the code set above | add `forge-comprehension-reviewer` |
| Mixed | the union of the per-language sets | one judge per family; dedup across families yourself |

Under about 50 changed lines with one concern, dispatch one axis and no judge: the axis whose hazard matches the change. Six reviewers on a five-line change is cost without coverage.

## Selection by risk

Read the diff for these risks and add the agent that owns each one.

| Risk in the change | Add |
|---|---|
| Auth, crypto, secrets, unsafe or FFI, tenant boundaries, new network input | `forge-security-reviewer` |
| Migrations, schema, backfill, a changed query plan | `forge-data-reviewer` (it needs the engine and version) |
| Deploy or runtime behaviour, timeouts, retries, log levels | `forge-sre-reviewer` |
| `.github/workflows/` changes | `forge-ci-reviewer` |
| Acceptance criteria exist | `forge-test-reviewer` (it refuses without them) |
| A rendered UI change | `forge-design-reviewer` |
| A PR body, report or doc with factual claims | `forge-claims-auditor` |

`forge-release-auditor` and `forge-incident-diagnoser` are standalone dispatches, never part of a per-change review: one audits a release cut, the other an incident's evidence.

## Required inputs

The agents stop or assume when their input is missing, so supply it:

- Every agent: the diff or commit range, the tree it applies to, and the previous round's findings marked as context.
- `forge-test-reviewer`: the acceptance criteria (the spec or PR body).
- `forge-data-reviewer`: engine and version, and a row estimate.
- `forge-security-reviewer`: the trust boundary and deployment model, or a stated assumption.
- `forge-sre-reviewer`: the deployment model.
- `forge-design-reviewer`: a URL or screenshot paths, and the states to check. Where the forge browser tools are absent, ask the caller for screenshots; do not assume a live page.
- `forge-release-auditor`: the version, tag and commit.
- `forge-incident-diagnoser`: the evidence window.

## Dispatch

Dispatch one family's axes in parallel, each as its own dispatch with no context from this conversation. When they all return, pass their reports to that family's `forge-review-judge`; the judge dedups, rules every input finding and assigns final severity. Cross-family dedup is yours.

## Rounds and the clean definition

A round is clean only when every dispatched axis has filed a report.

An axis that times out, errors, or returns no report has not reviewed. Send it the same brief once more. If the second attempt also yields no report, the round records that axis as **not run**: a missing report is not an empty finding list, and no round with an axis absent can close clean.

Round two starts at the previous round's fixes: every axis re-reads the hunks it flagged before it reviews anything else.

The loop stops at three rounds. There is no fourth: escalate instead, with the structural read - what still fails, why the fixes are not converging, and what decision the change needs.

## Ledger

Carry two lists from round to round.

- **Settled**: once a finding is answered with a source the reviewer can open, or taken as a risk the caller writes down, it stays answered. A later report that repeats it in the same place does not get reopened.
- **Fixed**: a fix is not an answer of that kind. When a later report repeats the finding, either the fix did not hold or the defect came back with a later edit; reopen it.

**Churn**: a fresh finding lands in the same place an applied fix touched, and undoing that fix would clear it. The fix was wrong, not the code: escalate rather than iterate.

**Anchors move.** Locate a finding each round by the context it quoted, read again in the current tree. Line numbers drift once edits land.

## Severity and the skip list

Severities are Critical, Important and Minor. The loop ends only when all three are zero within the three-round cap.

A finding that is not fixed is recorded in the **skip list** with its reason: accepted risk, pre-existing, or out of scope. Never silently drop a finding; a dropped finding is indistinguishable from a clean one.

Pre-existing findings are reported and asked about, not fixed in this change.

## Fix ownership

The session that invoked the loop owns the blocking fixes. When a lead runs the loop on a worker's cut, the lead fixes in line with the worker frozen: the worker does not fix review findings itself.

One commit per finding while the loop runs; squash at hand-over.

## Verify

CI at the reviewed head is the verify step for a pull request. A worker session does not run the project's local full gate. Where the project has no CI, run the project's own gate once at the head. Other projects keep their own verify command; name it when you start.

Merge only on a head that has been reviewed and whose CI is green. An approval belongs to the commit it read: a push after it makes that head unreviewed.

## Spec axis

When a spec or plan exists, `forge-readiness-reviewer` audits it and `forge-comprehension-reviewer` reads it as a fresh reader. When none exists, read the originating issue yourself and check the diff against it. For the PR body's factual claims, dispatch `forge-claims-auditor`.

## Report

Close with: the agent types dispatched and why, the rounds run, the findings by severity per round, the fixes applied, the settled ledger, the skip list, and the verdict.
