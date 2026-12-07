---
name: forge-hook-scope-guide
description: "Chooses where a hook lives - a project setting committed with the tree, a plugin, or a person's own configuration - from who needs it, whether it is versioned and how long it persists, and names the security note each scope carries. Use when a hook's home is in doubt, or when the user says project hook or global hook. Not for writing the hook (forge-hook-authoring), not for auditing it (forge-hooks-eval)."
---

# forge-hook-scope-guide

Not for writing the hook (forge-hook-authoring), not for auditing it (forge-hooks-eval).

Board: none.

Forge ships no hooks. These steps are for a project that keeps its own hook configuration: behaviour forge depends on belongs in shipped text, never in a user-scope hook.

## Step 1

Answer the three questions: audience, version control, persistence. A hook only one person needs is not a team decision; a hook the team needs is not a private one; a hook that must persist beyond one project is not a project setting.

writes: the answers.

## Step 2

Select one scope and name its file and precedence: a plugin's hook file serves its users while the plugin is enabled and loads itself, so it is never listed again in the plugin manifest; a project setting is committed and serves everyone who checks out the tree; a person's own configuration serves every session on the machine and is never committed. Scopes do not override each other - every matching hook runs, in parallel - so state what else will run beside the chosen one.

writes: the scope decision.

## Step 3

Name the security note each scope carries: a person-wide scope applies to every session on the machine, and a committed scope runs for everyone who checks out the tree, so a guard one person relies on is reviewed as shared code rather than a local preference.

writes: the security note.
