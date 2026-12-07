---
name: forge-utility
description: "Scores a candidate action by utility - expected gain minus weighted step cost, uncertainty and redundancy - and stops when no action clears the floor. Use this skill whenever a procedure decides whether to dispatch an agent, call a tool, verify or stop, or the user says is this worth it; invoke it before committing to the step. Not for the decision model's own asks (the System One tools), not for cost recording (forge-usage-logging)."
---

# forge-utility

Not for the decision model's own asks (the System One tools), not for cost recording (forge-usage-logging).

Board: none.

## Step 1

List the action space: respond, retrieve, call a tool, verify, delegate, stop.

writes: the candidate list.

## Step 2

Score each by gain minus the weighted costs, with the floor named: gain on a stated scale where a speculative action never takes the top band, the step cost rising as the budget depletes and scaling with the model tier, uncertainty as a tiebreaker only, and redundancy against actions already taken and scopes already assigned to a running agent.

writes: the scores.

## Step 3

Take the highest action above the floor, or stop when none clears it; stop also when the step budget is spent or the chosen action is stop, and record a high-gain override with its value.

writes: the decision.

## Step 4

Record the winning action and its score, with the breakdown when it overrides a lower-scoring option.

writes: the decision note.
