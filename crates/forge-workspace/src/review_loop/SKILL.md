---
name: review-loop
description: Use when a lead is reviewing a change - a worker's or the lead's own - before merge - dispatches forge review agents on the axes the diff needs, sends the findings it can anchor to the authoring worker, or the worker spawned for the fix when the lead authored the cut, and re-reviews until zero open findings, the churn rule, a return to plan, or the cap's final round; a cut abandoned or superseded closes. Runs on a local branch head, a pull request branch, or a working-tree diff.
argument-hint: "the local head SHA or branch when no PR exists, the PR number when one does, or the working-tree diff scope; the round number and the previous round's findings on a resume"
---

# Review Loop

Review one change with parallel forge agents, send the findings it can anchor to the authoring worker, or to the worker spawned for the fix when the lead authored the cut, and re-review until the loop reaches its terminating state. The loop owns the rounds, the ledger and the verdict; the authoring worker, or the worker spawned for a lead-authored fix, owns the fixes.

The caller is the lead running the loop. The user is asked through the lead's own ask surfaces in exactly four cases: an ask-changing disposition, a decision that blocks the lead, the feature look, and a fact only the user has. The lead also reports to the user at the cap presentation, the close, and a missing-agent stop. An ask-changing disposition abandons the original ask, changes its scope, or ships a known-bad. The lead asks directly when a decision blocks it, and otherwise raises a user wait on the cut's row carrying its recommendation. A fact only the user has is asked as a clarification. The lead may re-scope within the original ask; a split that changes what lands goes to the user. The feature look is the user's own gate, not an ask.

Terms: the cut is the change under review; the reviewed diff is the three-dot range Head and tree names; generated files are lockfiles and generated assets; one concern is a single hazard; a nit is a Minor; hand-over is the worker's hand-back at the end of its fixes, its final reply naming the final head; a filing axis is the axis that reported at least one finding - where several axes reported the same finding, record the axis the judge's anchor row cites, or all reporting axes; returned to its plan means the lead posts the verdict and reasons on the PR and the row (for a cut with no PR, on the row alone), closes the PR unless the re-scope reuses it (then it stays open, marked so), keeps the branch, and revises or splits the plan before any new work; a verifiable claim is an assertion whose truth can be checked against the repository, a test, or a recorded output; a family is one language's axis set (Rust, Go, or TypeScript/Svelte) with its judge, and a mixed diff has one judge per family; a feature adds or changes user-visible behaviour, a fix restores intended behaviour, and the plan records the class the user decided.

## When

A lead runs the loop on every worker's local head before the reviewed head is pushed by the lead, on any open worker pull request still in hand at session start or on a resume, and on a cut the lead authored itself. A worker never runs it on its own cut. A non-lead caller routes an ask-changing disposition through its lead.

Reviewers are subagents dispatched by agent type with the Agent tool, with fresh context. Never spawn a worker session as a reviewer - unless the user keeps a long-lived reviewer worker, which is the one sanctioned worker reviewer. When the user says the project keeps a long-lived reviewer worker, that worker is the reviewer: brief it one axis at a time with `agents__send_message`, it reports once per axis, a family's judge still rules its axes' reports, and an axis it does not cover is dispatched as a normal Agent-tool subagent; if that axis cannot be dispatched at all it is undispatchable and the cut returns to its plan. A reviewer spawned as a worker otherwise lingers as a durable row and a worktree after its round ends.

A session resuming with a local head or a PR in hand enters at the ledger's round and head SHA, not at round one; with no row, the lead mints one and enters at round one.

## Scope and size gate

Review one change: the local branch head, the PR branch, or the working-tree diff, plus the originating issue or spec text when one exists.

Read the size from the reviewed diff before dispatching. Count changed lines excluding lockfiles and generated files, plus the file count. Past more than 400 changed lines or 50 files, stop before dispatching and put the split to the user as a scope change, with the numbers. Detection falls off well before that bound: a review of a diff nobody can hold is a review of its summary.

## Head and tree

The reviewed head is the local branch's commit SHA, never the live checkout; its base is `git merge-base <head> origin/HEAD`, else `git merge-base <head> @{upstream}`, else HEAD~1 - the lead records in the verdict which rung fired, since HEAD~1 turns a multi-commit cut into a one-commit diff and the size gate reads that diff - and the reviewed diff is `git diff <base>...<head>`. `origin/HEAD` is the project's integration branch as the project states it; where it declares another, the lead uses that branch, and a PR in hand names its `baseRefOid`. The commands run in the worker's worktree for a worker-authored cut, the lead's own checkout for a lead-authored one, and any checkout of the repo the PR lives in for a PR in hand. Reviewers read the local head from the shared object database (`git show <sha>:<path>`); add a detached throwaway worktree at the head SHA for the mutation pass and give every dispatch that path and the base SHA. Nothing is pushed while the loop runs; the size gate, every dispatch and the Pre-existing test (the defect exists at the base; read the base) use that range. Remove the worktree after the round. A pushed branch - a pull request already in hand - reads the same way: its head is the PR's `headRefOid` and its base the PR's `baseRefOid`, read with `gh pr view <n> --json headRefOid,baseRefOid,headRefName` in the repo the PR lives in (`gh -R <repo>`), and both are fetched into that repository (`git -C <repo> fetch`). When the loop is clean the project's push policy decides. For a cut not yet pushed: where it carries a push-and-merge override - an explicit override the user recorded in the project's CLAUDE.md or its project memory that lets the lead push and merge without a per-action ask - the reviewed SHA is pushed exactly (`git -C <repo> push origin <sha>:refs/heads/<branch>`) and the PR opened, its body recording that SHA (`gh -R` names the repo, or the cwd where the checkout is); where it carries none, the cut stays local: the lead puts the reviewed head and its evidence to the user - the cut's board row, or the look door where the cut has one - and the push waits on that answer; for a feature cut that answer is the same ask as its `verify: user` look - one ask, not two, and the same user answer serves both. For a PR already in hand: with an override the PR exists, the reviewed SHA is its head, and the clean step updates its body, never opens one; without one the user's word gates the merge, not a push. For a worker-authored cut with no PR yet, the branch is the one the worker reported - by default its `worktree-<label>`, confirmed in the report; a lead-authored branch is the lead's own; for a PR already in hand, the branch is its `headRefName`. The push carries exactly the reviewed SHA, so the approval stays anchored to the commit it read. Anything that changes after the push makes that head unreviewed, and the loop re-runs before merge. A working-tree diff is committed to a temporary WIP commit before review: by the authoring session for a worker-authored diff, and by the lead for a lead-authored one - committing its own tree is not fixing. The reviewed head is that SHA; the reviewed head, base, detached worktree and dispatch inputs apply as for a branch, while there is no PR head branch and the WIP is never pushed. Its base is `git merge-base <head> origin/HEAD`, else `git merge-base <head> @{upstream}`, else HEAD~1. The verdict names the SHA.

Configured means the project declares its mutation recipe or tool - a `mutate` recipe, or the project's CLAUDE.md or README names one. The pass covers the diff's files that are in the tool's set and runs once at each reviewed head in the detached worktree, never the live checkout. A survivor is a mutant the tests did not kill; an equivalent mutant cannot be killed by any test and is not a missed case. The lead runs the pass and screens each survivor for equivalence before routing it, recording "screened equivalent" in the ledger; the ledger and the close record the pass - ran, the survivor count, and the count screened equivalent; a survivor that stands becomes a finding whose evidence is the missed case. When the project has none, the pass does not run, and the ledger and the close say so.

## Roster

Dispatch only `forge-*` agents. If an agent type named here is absent from the session's catalogue, stop and report that the release's agents are not installed; report it to the user and on the cut's row. The skill being present says nothing about the agents. Never substitute a general-purpose agent: one that already holds the author's context repeats the author's blind spots.

Each agent's own definition carries its contract; the definitions are the installed `<config_dir>/agents/forge-*.md`. Dispatch it by name and give it that contract's required inputs; do not send every reviewer one template.

## Selection by diff

Choose the base set from the diff's paths.

| Diff | Dispatch | Then |
|---|---|---|
| Rust (`*.rs`) | `forge-rust-soundness-reviewer`, `forge-rust-concurrency-reviewer`, `forge-rust-api-reviewer` | `forge-review-judge` |
| Go (`*.go`, `go.mod`) | `forge-go-errors-reviewer`, `forge-go-concurrency-reviewer`, `forge-go-api-reviewer` | `forge-review-judge` |
| TypeScript / Svelte | `forge-ts-logic-reviewer`, `forge-ts-ui-reviewer` | `forge-review-judge` |
| Shell / Nix (`*.sh`, `*.zsh`, `*.bash`, `*.nix`) | `forge-shell-reviewer` | No judge |
| Docs, config, other | `forge-code-reviewer` | No judge; add `forge-claims-auditor` when the issue, a commit message or the draft PR body file asserts a verifiable claim, and `forge-comprehension-reviewer` when the diff includes a doc page or one of those asserts a verifiable claim |
| A plan, spec or brief | `forge-readiness-reviewer`, `forge-comprehension-reviewer` | No judge |
| A code change where a doc page is in the diff or the issue, a commit message or the draft PR body file asserts a verifiable claim | the code set above | add `forge-comprehension-reviewer` |
| Mixed | the union of the per-language sets | one judge per family; dedup across families as the lead |

Under 50 changed lines with one concern, one axis replaces the base set and no judge runs: the axis whose hazard matches the change. Where several hazards or none match, the default is `forge-rust-api-reviewer` for Rust, `forge-go-api-reviewer` for Go, and `forge-ts-logic-reviewer` for TypeScript/Svelte; anything else gets `forge-code-reviewer`. Risk additions still apply, so a 40-line auth change still adds `forge-security-reviewer`. Six reviewers on a five-line change is cost without coverage.

## Selection by risk

Read the diff for these risks and add the agent that owns each one.

| Risk in the change | Add |
|---|---|
| Auth, crypto, secrets, unsafe or FFI, tenant boundaries, new network input | `forge-security-reviewer` |
| Migrations, schema, backfill, a changed query plan | `forge-data-reviewer` (it needs the engine and version) |
| Deploy or runtime behaviour, timeouts, retries, log levels | `forge-sre-reviewer` |
| `.github/workflows/` changes | `forge-ci-reviewer` |
| Acceptance criteria exist | `forge-test-reviewer` (it refuses without them) |
| A rendered UI change | `forge-design-reviewer`; the lead drives the page, failing that asks the authoring worker for screenshots (a lead-authored cut's lead supplies them), failing both the axis is not run and the close records it |
| An issue, spec, commit message, draft PR body file, report or doc with verifiable claims | `forge-claims-auditor` |

Find the acceptance criteria from the issue or spec text, the draft PR body file's link, or the branch name; when neither names them, ask the authoring worker, or for a lead-authored cut have the lead state them or record that none exist. With no criteria, skip the test axis and record in the close that criteria are absent; a deliberately skipped axis is not a not-run axis.

`forge-release-auditor` and `forge-incident-diagnoser` are standalone dispatches, never part of a per-change review: one audits a release cut, the other an incident's evidence.

## Required inputs

The agents stop or assume when their input is missing, so supply it. The list below is a floor, not the whole contract: the agent's own definition is authoritative.

- Every agent: the diff or commit range, the tree it applies to (the detached worktree path and the base SHA), the previous round's findings marked as context, and the originating issue or spec text when one exists.
- `forge-shell-reviewer`: the shells and platforms the scripts run on.
- `forge-test-reviewer`: the acceptance criteria, and the project's test command and suite layout.
- `forge-ci-reviewer`: the workflows that gate the PR and their visibility at the head.
- `forge-data-reviewer`: engine and version, a row estimate, and the migration's deploy model.
- `forge-security-reviewer`: the trust boundary and deployment model, or a stated assumption.
- `forge-sre-reviewer`: the deployment model.
- `forge-design-reviewer`: a URL or screenshot paths, the states to check, and the intended design.
- `forge-claims-auditor`: the commands it may run to verify a claim.
- `forge-release-auditor`: the version, tag and commit.
- `forge-incident-diagnoser`: the evidence window.

## Dispatch

Dispatch one family's axes in parallel, each as its own Agent-tool subagent with fresh context and no context from this conversation. When they all return, pass their reports to that family's `forge-review-judge`, along with the diff or tree those reports reviewed; the judge dedups, rules every input finding and assigns final severity. Every entry the judge lists under its "Seen in adjudication" enters the round's findings with a severity - the judge's when it names one, the lead's otherwise - takes a ledger state (open by default, unless a Severity rule files it), and is routed like any finding. None is dropped. The judge's line - its one row in the judge's report - is the entry's anchor: the lead verifies it in the tree and supplies the anchor, and an in-scope entry that cannot be anchored returns the cut to its plan; an out-of-scope one is filed, and one that is not real is withdrawn by name. An axis's "Seen, not mine" line is a finding candidate: merged where the named sibling reported it, otherwise entered with the lead's severity and anchor. Cross-family dedup is the lead's. Where the selection table names no judge, the lead does the dedup and the severity ruling those rows would otherwise get. The judge pass runs after the axis retries settle; a judge that errors or returns nothing twice is taken over by the lead, recorded "judge not run", and that IS the round's judge disposition, so the round may close clean with the record carried into the close and verdict; the final round is exempt, having no judge by rule.

## Rounds and the terminating state

A round is one dispatch wave of the selected axes plus each family's judge pass. A retried axis does not start a new round. The final round has no judge.

A round is clean only when every dispatched axis has submitted a report and no finding stands open.

An axis that cannot be dispatched at all is **undispatchable**, and the cut returns to its plan. An axis that is sent and times out, errors, or returns nothing has not reviewed. Send it the same brief once more; a second timeout or error follows the same rule as a second empty return. If the second attempt fails either way, the round records that axis as **not run**: a missing report is not an empty finding list, and no round with an axis absent can close clean. A not-run axis means the round is not clean and the cut does not merge. The not-run axis is carried into the close, the verdict and the PR's review line; no merge hides it. At round three a not-run axis triggers the presentation, and the final round re-dispatches the not-run axes, which re-run their original axis brief over the reviewed diff at the final head; their reports must cover their axes. The final round is clean only when every re-dispatched axis reported with its axis covered and no finding stands. At the final round, a filing axis that returns nothing twice makes the verdict returned to plan, named in the close and the PR's review line; the ordinary rounds carry a not-run axis instead.

Round one has no prior list. From round two, the previous round's findings are verification context, not an agenda: every axis re-reads the hunks it flagged before it reviews anything else, then reviews the change afresh, and the judge rules whether a finding is reopened. A reviewer that starts from last round's list inherits its blind spots.

**Who verifies a fix commit.** During rounds two and three a fix commit is verified by the next round: each axis re-reads its flagged hunks first, then reviews the change afresh, and the judge rules any reopening. At the cap the final round is the post-cap fix verification: the axes that filed findings re-read their fix hunks at the new head, and each axis not run re-runs its original axis brief over the reviewed diff at the final head, with a report that covers its axis; no judge runs; the lead rules any new finding; the final round is clean when every re-dispatched axis reported with its axis covered, no filing axis reopened a finding, and no new finding stands. The final round's reports are pinned to the head they read; a commit after that is a delta read by the filing axes plus the lead, as after the lead's read, and an open finding there returns the cut to its plan. After the final round is clean the lead re-reads the fix hunks at the final head, and under the project's push policy pushes exactly that SHA (`git -C <repo> push origin <sha>:refs/heads/<branch>`) and opens the PR (`gh -R` names the repo, or the cwd where the checkout is); the lead's read supplements an axis re-read, never replaces it. A commit after the lead's read is a delta read by the filing axes plus the lead, not a new round; the delta read covers the commits made since the read head, the filing axes read their fix hunks in that range, and the lead reads the same range. No judge runs in the delta read or the final round; the lead rules a new finding and a disputed reopen. A disputed reopen is a filing axis reopening a finding the worker reported fixed; if the lead cannot rule it, the cut returns to its plan. If the delta read raises an open finding the cut returns to its plan - the cap is spent.

## Ledger

The ledger lives on the cut's task row - the board row the lead mints for the cut; the PR is attached once it exists - in its detail, refreshed after each round with: the round, the reviewed head SHA, each finding's state and the axis that filed it, the settled answers with their sources, the axes not run, and the no-CI gate command where the project has none. A finding's state is one of **open**, **fixed** (awaiting verification), **verified-fixed**, **settled** (answered with a source and stays closed), **filed** (an issue link, distinct from a filing axis), **accepted** (the user's word), or **withdrawn** (sent wrong or not real). The filing axes' re-read moves fixed to verified-fixed or reopens it. The close repeats those fields. A cut always mints a row: the lead mints one and links the PR when none exists. A resume reads the row for the round and head SHA and continues from there. When the worker's fix commit lands, refresh the ledger's head SHA and the findings' states (fixed, awaiting verification); a resume at that state re-enters from that head. A returned-to-plan verdict keeps the row open (or reopens it) with the verdict; a feature's `verify: user` row is completed by the user's approve, which comes before the merge, and a cut with no look gate completes at the close; where it has no epic, the board's same-pass delete rule applies. For a row with no children and no epic above it, the same-pass delete removes at its completion - the approve for a look, the close otherwise - and the close's record still lands in the user's chat, and in the PR body when there is one; a root epic stays completed and its tree archives when the root completes.

- **Settled**: an answer the reviewer can open, recorded with its source; the finding takes the settled state and stays closed. The lead records the answer and its source in the next round's brief under settled; the judge receives the settled answers with their sources and rules a repeat. A repeat of a settled answer is neither new nor reopened; the judge rules it in a round and the lead is the final word, while in the final round and the delta read the lead rules it alone - it stays closed while its source holds, otherwise it reopens.
- **Fixed**: a fix is not an answer of that kind; a fixed finding awaits verification. When a later report repeats the finding, either the fix did not hold or the defect came back with a later edit; reopen it. A Confirmed (the judge's ruling, as its agent contract defines it) on a verified-fixed finding reopens it.
- **Churn**: a fresh finding lands in the same place an applied fix touched, and undoing that fix would clear it. The fix was wrong, not the code: return the cut to its plan rather than iterate.

**Anchors move.** Every finding carries the code it quoted, the reviewer's evidence snippet; the judge passes it through, and the ledger records it. A finding keeps its identity by that anchor context plus its subject, re-located in the current tree each round. Line numbers drift once edits land.

## Severity and where findings go

Severities are Critical, Important and Minor. The loop ends at zero open findings, at the churn rule, at a return to its plan, or at abandonment or supersession; nothing else closes it. The cap's ending is the clean final round or the remainder's return, not the cap itself.

Every finding is carried with its state; none is dropped. A dropped finding is indistinguishable from a clean one.

A finding about an absence is anchored to the nearest enclosing symbol, the spec or issue line, or the hunk where the behavior belongs. When even that is impossible, an in-scope finding returns the cut to its plan: it is never filed and never withdrawn. Withdrawn stays for a finding sent wrong or not real.

An in-scope finding that can be pointed at is kept open; one that cannot returns the cut to its plan, never filed and never withdrawn. An out-of-scope one is filed; withdrawn is only for a finding sent wrong or not real. The return-to-plan triggers are: churn; anything left after the final round; an unrulable disputed reopen; an unreproducible finding still present at the head; a dead fix owner that cannot be resumed; an axis that cannot be dispatched; a final-round filing axis that returns nothing twice; and an unanchorable in-scope finding.

- **Pre-existing**: the defect exists at the base SHA; verify by reading the base. File it as an issue in the project's tracker (GitHub), its title or body carrying "pre-existing, not yet root-caused" and assigned to the lead; link it on the row and in the PR body when there is one, and add a board row that links it - forge's board always exists. It is not fixed in the cut, not sent to the worker, and not an open finding for the cap or the merge test.
- **Out of scope**: introduced or exposed by the cut but outside its acceptance criteria. When criteria are absent, the issue, spec or plan text governs the boundary; with none, the cut's stated intent in the PR body or row does. File it as an issue in the project's tracker (GitHub); link it on the row and in the PR body when there is one, and add a board row that links it - forge's board always exists. It is not fixed in the cut, not sent to the worker, and not an open finding for the cap or the merge test.
- **Accepted risk** is not a bucket. A finding the cut intends to ship with is an ask-changing disposition: the lead presents it to the user with the reason, and the user's explicit acceptance is recorded in the cut's row now and in the PR body or draft body file when one exists - the finding, the reason, who accepted it, and the head. Without that acceptance, a remaining finding means no merge.

The ledger records each finding's state, and the close carries it.

## Fix ownership

The fix owner - the worker that built the cut, or the worker spawned for a lead-authored fix - owns every finding the lead sends, at every severity and nit. The lead hands each finding over naming the file and line, the defect, the failure scenario and the fix direction; the fix owner implements it, and the lead reviews the fix. The cap governs what remains at round three, not who fixes. A lead-authored cut's findings go to a worker spawned for the fix; the lead does not fix its own reviewed change. When the lead authored a working-tree diff, the lead commits the pre-review WIP, and the spawned fix worker commits its fixes as the next WIP head. A dead fix owner is resumed with the same label; if it cannot be resumed, the cut returns to its plan.

The lead decides what is sent: a finding it cannot point at on the reviewed head is not sent, and one sent wrong is withdrawn by name. The lead sends its consolidated list to the worker's label with `agents__send_message` - the judge's report where one ran, the lead's own dedup where none did, every family's judge report on a mixed diff, with raw axis reports never bypassing judges - one message per round naming the head SHA it read. The worker confirms each finding at that SHA - a confirmation is a reproduction at the named SHA. A finding the worker cannot reproduce comes back to the lead, who re-reads the anchor: still present at the head means the cut returns to its plan; not present means the finding is withdrawn by name. The worker applies one commit per finding on the same local branch, and squashes at hand-over before its final reply naming the final head. The lead re-reads the fix hunks at that SHA and, under the project's push policy, pushes exactly that SHA (`git -C <repo> push origin <sha>:refs/heads/<branch>`) and opens the PR (`gh -R` names the repo, or the cwd where the checkout is); no changed head is pushed without a new read. The worker lives until the PR that carries the reviewed head merges, or the cut closes; in a project with no override the push itself waits on the user's word, and a refusal closes the cut.

One commit per finding while the loop runs; squash at hand-over, before the final head is reported and pushed. On a worker-authored working-tree diff the authoring session commits the WIP and owns its fixes; on a lead-authored one the lead makes the pre-review WIP and the fix worker commits the fixes. The per-finding commit rule applies to branch reviews, and the close says the WIP commit was never pushed. The verdict names the reviewed SHA.

## The cap

Round three ends the ordinary rounds. When it ends with any finding open or any axis not run, the lead presents the state: every open finding with its severity, what still fails, why the fixes are not converging, the proposed fix for each, and every axis not run with its attempts. The presentation is a short block written on the cut's row now, and in the PR body or draft body file when one exists, and the presentation reaches the user when anything remains after the final round, or when what remains is an ask-changing disposition.

Then one final round runs: the authoring worker, or the worker spawned for a lead-authored fix, fixes every remaining finding, the filing axes verify the fix hunks, and each not-run axis re-runs its original brief, as the Rounds section states. No judge runs. The final round is clean only when every re-dispatched axis reported with its axis covered, no filing axis reopened a finding, and no new finding stands.

If anything remains after the final round, there is no further round and no merge. The cut returns to its plan: the lead may re-scope within the original ask, and a split that changes what lands goes to the user before anything is cut down. When what remains is an ask-changing disposition, the lead puts it to the user and waits.

The cap carries its reason: a fix is roughly three times as likely as an ordinary change to induce the next finding, so past round three the loop is reviewing its own output.

## Verify

CI at the reviewed head is the verify step, under the project's push policy. Where the project carries a push-and-merge override recorded in its CLAUDE.md or its project memory, the loop runs to convergence first, then the reviewed SHA is pushed exactly and the PR opened with its body from a file recording that SHA, and the checks are read at that SHA. Where it carries none, the loop ends clean at the local head and the push, the PR and CI wait for the user's review or word - the lead puts the reviewed head and its evidence to the user, the cut's board row or the look door where the cut has one, and for a feature cut that answer is the same ask as its `verify: user` look - one ask, not two, and the same user answer serves both. On GitHub `gh pr checks --required` is how the gating checks are read; it reads the PR's current head, so at verify time require the PR head to equal the reviewed SHA, or read the check-runs API for that SHA. A check names its workflow. A red at the reviewed head is a finding when the cut caused it, and a gating red is Critical. A cut-caused red goes to the worker like any finding, and its fix is a local commit that re-runs the loop before the next push; a red the cut did not cause is recorded on the row with its cause, re-run, and named in the close, and the merge waits on green. The gate is absolute. A suspected flake is re-run; the re-run and its result are named in the close.

Green means every gating workflow is green at that SHA. Where the project has no CI, read the project's declared gate command from its docs (CLAUDE.md or README); if none is declared, ask the user. Record the command in the ledger. For a working-tree diff the reviewed head is the WIP commit SHA named in the verdict; its WIP is never pushed, so CI cannot run - its verify is the project's declared gate command run locally at the WIP head, recorded in the ledger and named in the verdict; a commit after the read makes that head unreviewed, and the loop re-runs at it.

Merge only on a head that has been reviewed and whose gates are green, and only after asserting the PR head equals the reviewed SHA with CI green at it. The merge condition also carries the project's merge policy as its own docs state it (its CLAUDE.md, project memory, or README), else CI plus this loop. A feature's cut is minted with a `verify: user` row, and its gate completes before the merge: the lead records the user's chat word with `tasks__approve` quoting it, or the user approves the board row; the close follows the merge; where the cut has no merge, the close follows the verdict. An approval belongs to the commit it read: a commit after the read makes that head unreviewed, and the re-review follows the Rounds rule.

The verdict vocabulary is: merged at a SHA; reviewed at a SHA; returned to plan; closed. Reviewed at a SHA is the closing verdict for a working-tree cut with no PR to merge; the loop ends clean there. Closed is the verdict when the cut is abandoned or superseded, not merged.

## Spec axis

When the reviewed diff is a spec or plan, `forge-readiness-reviewer` audits it and `forge-comprehension-reviewer` reads it as a fresh reader. Otherwise, read the originating issue yourself and check the diff against it. For the verifiable claims of the issue, the spec, the commit messages and the draft PR body file, dispatch `forge-claims-auditor`.

## Report

Close with: the agent types dispatched and why, the rounds run, the findings by severity per round, the fixes applied, the final ledger with every finding's state, and the verdict. The close goes to the user and the cut's row; when a PR exists, the PR body too. The close follows the merge; where the cut has no merge - a working-tree cut, one abandoned or superseded, or a return to its plan - the close follows the verdict. The PR's review line is one line in the PR body when one exists - the verdict, the axes not run, and the loop's outcome; the cap block goes on the cut's row now, and on the PR body when one exists, and in the close. Carry the axes not run into the close, the verdict and the PR's review line. When the close is for a working-tree diff, say the reviewed SHA was a temporary WIP commit never pushed.
