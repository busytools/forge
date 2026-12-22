---
name: forge-review
description: "Verifies a change adversarially and decides whether it may land - selects the forge review agents the diff needs, dispatches fresh axes in parallel, adjudicates with the judge, keeps the ledger on the row, drives findings to zero across every severity, runs the three-round cap and final round, anchors the reviewed SHA, and reads CI at that SHA. Use when a PR or local head is ready, when the user says review, verify, 'is it ready' or 'run the reviewers', when a thread reaches verification, or when the orchestrator does the smaller final look. Not for authoring fixes (the fix owner does), not for merging (forge-orchestrate prepares, the user presses), not for writing the plan or spec (forge-thread)."
---

# forge-review

Not for authoring fixes (the fix owner does), not for merging (forge-orchestrate prepares, the user presses), not for writing the plan or spec (forge-thread).

Board: the ledger fields on the row.

## Step 1

Resolve the size gate, the base and the head with forge-requesting-code-review.

writes: the reviewed range on the row.

## Step 2

Select the axes by paths and risk with forge-review-loop's Selection by diff and Selection by risk tables. Invoke forge-review-loop and forge-dispatching-parallel-agents; score the findings with forge-evaluation-framework and judge per family. The pointer below names the agents and skills for each kind of change, including the skill axes (the entries that name a skill rather than an agent) the tables do not list.

- Rust crate: the family's selected axes; `forge-rust-soundness-reviewer`, `forge-rust-concurrency-reviewer` and `forge-rust-api-reviewer`. For a Rust crate the family's selected axes dispatch (all three when no narrower axis fits).
- Go package: the Go family agents; `forge-api-review` for an exported API with no family agent.
- TypeScript or Svelte: the TS logic and UI agents; `forge-ux-review`, `forge-accessibility` and `forge-touch-and-mobile` for UI; the `forge-design-reviewer` agent for rendered states; `forge-review-animations`, `forge-interrupt-ui` and `forge-animation-performance` for motion findings.
- Shell or Nix: forge-shell-reviewer.
- Makefile or justfile: forge-makefile-reviewer.
- Docs, config or another language: forge-code-reviewer; a plan, spec or brief: forge-readiness-reviewer and forge-comprehension-reviewer; factual claims: forge-claims-auditor.
- Data layer or migration: forge-data-reviewer.
- CI workflow: forge-ci-reviewer.
- Operational readiness: forge-sre-reviewer.
- Tests: forge-test-reviewer (criteria, gaps and over-testing); `forge-mutation-testing` on a test-strength pass.
- Error or control-flow change: none specific; `forge-error-patterns`.
- Manifest or lockfile: none specific; `forge-supply-chain-advisory`.
- Security surface: forge-security-reviewer; `forge-harden` for the remediation pass.
- Architecture or boundary move: forge-system-designer for a design; `forge-architecture-review` for the change-level read.
- Performance-sensitive diff: forge-performance-reviewer.
- Numeric or algorithmic change: forge-math-reviewer.
- Financial, medical or high-reliability code: forge-safety-critical-reviewer.
- High risk tier from `forge-risk-classification`: add security, data, SRE and supply-chain; `forge-supply-chain-advisory`.
- Foreign project with no matching family: none; `forge-unified-review`.
- Any family's adjudication: forge-review-judge; `forge-evaluation-framework` rubric.

`forge-release-auditor` and `forge-incident-diagnoser` are standalone dispatches outside a per-change review: one audits a release cut, the other an incident's evidence.

writes: the axis list and the judge reports.

## Step 3

Keep the ledger on the row.

writes: the ledger fields.

## Step 4

Fix loop with forge-receiving-code-review: file each finding in the ledger the fix owner works from; reproduce at the named SHA; one commit per finding; re-review; delta read (the commits since the read head, read by the filing axes, not a new round).

writes: the ledger states and the fix commits.

## Step 5

Cap: three rounds, the final round, the presentation block (every open finding with its severity, what still fails, why the fixes are not converging, the proposed fix, and every not-run axis, written on the cut's row and the PR body); non-convergence to the user.

writes: the cap block and the final-round reports.

## Step 6

Anchor track (orchestrator only): run forge-anchor.

writes: the anchor findings.

## Step 7

Verdict with forge-verification-before-completion; the merge is forge-orchestrate's.

writes: the verdict and the close.
