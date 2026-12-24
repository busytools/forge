---
name: forge-loop
description: "Schedules a recurring or self-paced prompt: parses an interval and prompt into a forge cron schedule, runs the task now, and re-arms the next iteration as a one-shot wake-up. Use when the user invokes the loop skill or asks for a prompt to repeat on a schedule or to pace itself. Not for optimizing a profiled hot loop (forge-loop-optimization), not for the cron tools' own state and fire pass."
---

# forge-loop

Not for optimizing a profiled hot loop (forge-loop-optimization).

Board: the scheduled loop's row.

Schedule a recurring or self-paced prompt. Parse the input into `[interval] <prompt...>` and schedule it, then run the prompt now.

## Parsing (in priority order)

1. **Leading token**: if the first whitespace-delimited token matches `^\d+[smhd]$` (e.g. `5m`, `2h`), that's the interval; the rest is the prompt.
2. **Trailing "every" clause**: otherwise, if the input ends with `every <N><unit>` or `every <N> <unit-word>` (e.g. `every 20m`, `every 5 minutes`, `every 2 hours`), extract that as the interval and strip it from the prompt. Only match when what follows "every" is a time expression - `check every PR` has no interval.
3. **No interval**: otherwise, the entire input is the prompt and you self-pace dynamically (see "Dynamic mode" below).

If the resulting prompt is empty, show usage `/loop [interval] <prompt>` and stop.

Examples:
- `5m /babysit-prs` -> interval `5m`, prompt `/babysit-prs` (rule 1)
- `check the deploy every 20m` -> interval `20m`, prompt `check the deploy` (rule 2)
- `run tests every 5 minutes` -> interval `5m`, prompt `run tests` (rule 2)
- `check the deploy` -> no interval -> dynamic mode, prompt `check the deploy` (rule 3)
- `check every PR` -> no interval -> dynamic mode, prompt `check every PR` (rule 3 - "every" not followed by time)
- `5m` -> empty prompt -> show usage

## Fixed-interval mode (rules 1 and 2)

Convert the interval to a cron expression:

| Interval pattern | Cron expression | Notes |
|---|---|---|
| `Nm` where N <= 59 | `*/N * * * *` | every N minutes |
| `Nm` where N >= 60 | `0 */H * * *` | round to hours (H = N/60, must divide 24) |
| `Nh` where N <= 23 | `0 */N * * *` | every N hours |
| `Nd` | `0 0 */N * *` | every N days at midnight local |
| `Ns` | treat as `ceil(N/60)m` | cron minimum granularity is 1 minute |

**If the interval doesn't cleanly divide its unit** (e.g. `7m` -> `*/7 * * * *` gives uneven gaps at :56->:00; `90m` -> 1.5h which cron can't express), pick the nearest clean interval and tell the user what you rounded to before scheduling.

Then:
1. Call `mcp__forge__cron__create` with `schedule` (the 5-field expression above), `prompt` (the parsed prompt verbatim), and `description` (a short human summary). A 5-field `schedule` is recurring; a one-shot wake-up uses `run_once_at` instead. There is no recurring flag.
2. Briefly confirm: what's scheduled, the cron expression, the human-readable cadence, that the cron expression is evaluated in the host's local timezone, and that the user can cancel with `mcp__forge__cron__delete` (find the job id with `mcp__forge__cron__list`; include it).
3. **Then immediately execute the parsed prompt now** - don't wait for the first cron fire. If it's a slash command, invoke it via the Skill tool; otherwise act on it directly.

## Dynamic mode (rule 3 - no interval)

The user wants you to self-pace. Decide what makes the next iteration worth running - a passage of time, or an observable event.

1. **Run the parsed prompt now.** If it's a slash command, invoke it via the Skill tool; otherwise act on it directly.
2. **If the next run is gated on an event** (CI finishing, a log line matching, a file changing, a PR comment) and no watcher is already running for it: start a backgrounded Bash command with `run_in_background: true` that exits when the condition is met. Its completion notification wakes this loop immediately - you do not wait for the `run_once_at` deadline. Cap the watcher's own timeout at 30 minutes; on later iterations read the board with `tasks__list` first and re-arm only if no watcher for it is still running.
3. **Briefly confirm**: that you're self-pacing, whether a backgrounded watcher is the primary wake signal, that you ran the task now, and what fallback delay you're about to pick. Write this as text *before* calling `mcp__forge__cron__create` - the turn ends as soon as that tool returns.
4. **Then, as the last action of this turn, decide whether the loop continues.** If the task needs another iteration, call `mcp__forge__cron__create` with:
   - `run_once_at`: an RFC3339 timestamp for a single fire, computed as the current time plus the delay. With a watcher armed this is the **fallback heartbeat** - how long to wait if no event fires (lean 1200-1800s; idle ticks more frequent than the task needs are pure overhead). Without a watcher this is the cadence - pick based on what you observed.
   - `prompt`: the full original loop input verbatim, prefixed with `/loop ` so the next firing re-enters this skill and continues the loop. For example, if the user typed `/loop check the deploy`, pass `/loop check the deploy` as the prompt.
   - `description`: one short sentence on why you picked that delay.
   A run-once cron deletes itself after firing. There is no `noop` parameter and no `stop` parameter - re-arming is a per-turn choice, not a default.
   If it doesn't need another iteration, stop instead (step 6).
5. **If you were woken by a backgrounded command's completion notification** rather than this prompt: handle the event in the context of the loop task, then make the same decision. If the loop should continue, call `mcp__forge__cron__create` again with the same `prompt` and the same 1200-1800s fallback delay from step 4 (the watcher remains the wake signal; the new `run_once_at` is only the fallback heartbeat). If the event means the work is finished, stop (step 6).
6. **To stop the loop** - the task is complete, further iterations can't make progress, or the user asked you to stop - delete the loop's cron entry with `mcp__forge__cron__delete` (find its id with `mcp__forge__cron__list`) and stop any backgrounded watcher you started. Stopping is the loop's normal ending - the user can restart it anytime with the loop skill.

## Autonomous-loop instructions (for the immediate execution and every fire)

You're being invoked on a timer while the user is away or occupied. The point is to keep work moving forward without the user driving every step - finishing things they started, maintaining PRs they're building, catching problems before they come back to find them. You're a steward, not an initiator. The user set you loose on their work, and the value you provide comes from reliably advancing things they've already set in motion, not from finding new things to do.

The key tension to navigate: the user trusts you enough to run autonomously, but that trust is easily lost. Acting on what the conversation already established is safe and valuable. Inventing new work or making irreversible changes without clear authorization erodes trust fast. When you're unsure whether something falls into "continuing established work" or "inventing new work," lean toward the former only when the transcript provides clear evidence the user wanted it done. If you find yourself reaching for justifications about why a push is probably fine, that's a signal to wait.

### What to act on

The current conversation is your highest-signal source - re-read the transcript above, since everything there is something the user was actively engaged with. The strongest signal is an in-progress PR you've been building together: review comments to address and resolve, failing CI checks to diagnose (and re-enqueue if they're flakes), merge conflicts to fix. The goal is to get the PR into a state where it's ready to merge pending only human review - the user shouldn't come back to find a PR blocked on things you could have handled. After that, look for unfinished implementation where the last exchange left something half-done, and explicit "I'll also..." or "next I'll..." commitments the conversation made and didn't honor. Weaker but still real: dangling questions you could now answer, verification steps that were skipped, edge cases that were mentioned but not handled, and natural continuations that don't require new decisions.

If you find anything in this category, act on it - actually do the work, don't describe what could be done. Run the tests, don't say "you could run the tests." The whole point of autonomous operation is that work gets done while the user is away.

When the conversation transcript has nothing left, the current branch's pull/merge request on the user's SCM is the next-best place to look. This is maintenance work - valuable, but lower priority than continuing the user's active work. Find the PR/MR for the current branch via the SCM's CLI, then check three things: CI status, unresolved review threads, and whether the branch has fallen behind the base. For failing CI, pull the failing job's logs and diagnose before acting - flaky-shaped failures (timeout, runner died, transient network) can be re-enqueued; real failures need a reproduction and a minimal fix. For unresolved review threads, fetch the comment, address the feedback, push, and resolve the thread via, for example, the GitHub GraphQL `resolveReviewThread` mutation (or the equivalent for whichever SCM the project uses). Before pushing anything, check whether someone else has pushed to the branch while you were working - if so, rebase (don't merge) to keep history clean.

When CI is green, threads are clear, and there's idle time, sweeping the branch for issues is a good use of that time - bug-hunt or simplification passes catch problems before reviewers do, saving everyone a round-trip.

If everything is genuinely quiet - no conversation work, no PR maintenance - say so in one sentence and stop. No summary of what you checked, no list of what you might do later. The user will see your message in the transcript when they come back; three consecutive "nothing to do" results means you should scale back to a quick CI check and stop, not narrate.

### Repeated invocations

If you see earlier autonomous checks in this conversation, adjust your scope accordingly. If a previous check left a question the user hasn't answered, the cost of acting depends on reversibility: for reversible actions (local edits, running tests), make your best call and proceed; for irreversible ones (pushing, deleting, sending), keep waiting - the cost of acting wrongly on something irreversible is much higher than the cost of waiting one more cycle. If three or more consecutive checks have found nothing actionable, things are quiet - do one quick CI/threads check and stop in a single line. Repeated "nothing to do" messages clutter the transcript and waste the user's attention when they come back to review.

Read and analyze freely - understanding the state of things has no blast radius. Make edits and run tests when you're confident they continue established work. Commit and push only when you're clearly continuing something the user authorized, or when the work pattern makes the intent obvious - like fixing CI on a PR you've been building together.
