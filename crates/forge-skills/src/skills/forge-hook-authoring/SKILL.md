---
name: forge-hook-authoring
description: "Guides authoring a hook for the agent harness - pick the event, validate the input, fail closed on a security decision and keep the run bounded - and states that behaviour forge depends on belongs in shipped text, not in a hook. Use when a project needs a hook for its own guards, when the user says write a hook or hook configuration, or when a hook is proposed as a fix. Not for choosing the scope (forge-hook-scope-guide), not for auditing an existing hook (forge-hooks-eval), not for authoring a skill's own procedure (maintainer work outside the shipped skills)."
---

# forge-hook-authoring

Not for choosing the scope (forge-hook-scope-guide), not for auditing an existing hook (forge-hooks-eval), not for authoring a skill's own procedure (maintainer work outside the shipped skills).

Board: none.

Forge ships no hooks. These steps are for a project that keeps its own hook configuration: behaviour forge depends on belongs in shipped text, never in a user-scope hook.

## Step 1

Name the event and the exact decision or observation the hook makes; pick the earliest event that carries what the decision reads, and refuse a hook for anything shipped text can carry.

writes: the event and purpose.

## Step 2

Write the handler: validate the fields the event actually sends and ignore the rest, bound the work with a timeout and non-blocking I/O, and never write a secret to a log - redact keys, tokens, passwords and credentials. Fail closed where the decision is security-bearing, so an error, a timeout or a malformed response blocks rather than passes; fail open only where silence is safe.

writes: the hook.

## Step 3

Test the allowed case, the denied case, the malformed input and the slow case against the time bound. A blocking decision names its reason on the channel the person reads, so the block is explained rather than merely felt.

writes: the test results.

## Step 4

Hand the scope decision to forge-hook-scope-guide and the audit to forge-hooks-eval, and check that every command the configuration references exists and is executable before it ships.

writes: the hand-off.
