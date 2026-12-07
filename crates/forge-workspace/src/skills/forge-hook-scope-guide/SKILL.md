---
name: forge-hook-scope-guide
description: "Chooses where a hook lives - a project setting committed with the tree, a plugin, or a person's own configuration - from who needs it, whether it is versioned and how long it persists, and names the security note each scope carries. Use when a hook's home is in doubt, or when the user says project hook or global hook. Not for writing the hook (forge-hook-authoring), not for auditing it (forge-hooks-eval)."
---

# forge-hook-scope-guide

Not for writing the hook (forge-hook-authoring), not for auditing it (forge-hooks-eval).

Board: none.

Forge ships no hooks. These steps are for a project that keeps its own hook configuration: behaviour forge depends on belongs in shipped text, never in a user-scope hook.

## Step 1

Answer the three questions: audience, version control, persistence.

writes: the answers.

## Step 2

Select one scope and name its file and precedence.

writes: the scope decision.

## Step 3

For a person-wide scope, state that it applies to every session on the machine.

writes: the security note.
