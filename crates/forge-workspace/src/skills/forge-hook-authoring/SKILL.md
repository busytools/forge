---
name: forge-hook-authoring
description: "Guides authoring a hook for the agent harness - pick the event, validate the input, fail closed on a security decision and keep the run bounded - and states that behaviour forge depends on belongs in shipped text, not in a hook. Use when a project needs a hook for its own guards, when the user says write a hook or hook configuration, or when a hook is proposed as a fix. Not for choosing the scope (forge-hook-scope-guide), not for auditing an existing hook (forge-hooks-eval), not for a skill's own procedure (forge-skill-authoring)."
---

# forge-hook-authoring

Not for choosing the scope (forge-hook-scope-guide), not for auditing an existing hook (forge-hooks-eval), not for a skill's own procedure (forge-skill-authoring).

Board: none.

Forge ships no hooks. These steps are for a project that keeps its own hook configuration: behaviour forge depends on belongs in shipped text, never in a user-scope hook.

## Step 1

Name the event and the exact decision or observation the hook makes; refuse a hook for anything shipped text can carry.

writes: the event and purpose.

## Step 2

Write the handler: validate the input, bound the work, fail closed where the decision is security-bearing.

writes: the hook.

## Step 3

Test the allowed case, the denied case and the malformed input.

writes: the test results.

## Step 4

Hand the scope decision to forge-hook-scope-guide and the audit to forge-hooks-eval.

writes: the hand-off.
