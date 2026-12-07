---
name: forge-hooks-eval
description: "Evaluates an existing hook against a fixed rubric - security, performance, compliance, reliability and maintainability - and returns each blocking issue with the line that carries it. Use when a hook changes, when the user says review the hook or audit the hook, or before shipping hook configuration. Not for writing the hook (forge-hook-authoring), not for choosing its scope (forge-hook-scope-guide)."
---

# forge-hooks-eval

Not for writing the hook (forge-hook-authoring), not for choosing its scope (forge-hook-scope-guide).

Board: none.

Forge ships no hooks. These steps are for a project that keeps its own hook configuration: behaviour forge depends on belongs in shipped text, never in a user-scope hook.

## Step 1

Read the hook's event, matcher and handler against the input it receives; check that every command or script the configuration references exists and is executable, and that the handler reads only the fields its event sends.

writes: the hook summary.

## Step 2

Score each rubric category and mark the blocking issue: security carries the largest weight and a security failure blocks whatever the total, performance reads the time bound (a guard that stalls the action is a defect), compliance reads the structure and the error paths, reliability reads the timeout, retry and failure behaviour, and maintainability reads the size and the naming. A score table with every category green and an unverified command in the handler is not a pass.

writes: the score table.

## Step 3

Return each finding with the failure it causes and the fix direction, and say whether the hook runs as a command or as an in-process callback so the signature it is judged against is the right one.

writes: the findings.
