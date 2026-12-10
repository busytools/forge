---
name: forge-subagent-testing
description: "Tests a skill in a fresh subagent - the obvious task, the paraphrase and the unrelated task - without priming bias, and records whether the skill fired. Use inside the monthly portfolio review or when a trigger is in doubt. Not for editing the description (forge-skill-authoring), not for scoring quality (forge-skills-eval)."
---

# forge-subagent-testing

Not for editing the description (forge-skill-authoring), not for scoring quality (forge-skills-eval).

Board: the trigger results in the portfolio ledger.

## Step 1

Write the three cases before the subagent starts, with the exact prompt text: the obvious task that names the situation, a paraphrase that avoids every trigger word, and an unrelated task a good description refuses. For the obvious and the paraphrase case, write the same prompt twice - once for a session with the skill installed and once for a baseline without it - so a fire is attributable to the description rather than to the request.

writes: the case list.

## Step 2

Run each case in a fresh session, and each baseline in its own fresh session; never reuse a session and never mention that a skill exists or is under test. Record the full response rather than a summary, because a fire is read from what the session did, not from what it says about the skill.

writes: the run records.

## Step 3

Record fired or not fired per case, with no retries inside the run: a fire on the unrelated case means the description is too broad, a refusal on the obvious case means it is too narrow, and a fire with no difference from its baseline means the prompt led the way.

writes: the ledger rows.
