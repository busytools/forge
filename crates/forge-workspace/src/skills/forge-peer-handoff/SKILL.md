---
name: forge-peer-handoff
description: "Hands a package to another project's agent and records it on the row. Use when the user says 'hand this to X' or 'ask the Y agent', or when a thread needs another project's work. Not for a local dispatch (forge-thread-lifecycle)."
---

# forge-peer-handoff

Not for a local dispatch (forge-thread-lifecycle).

Board: the peer and package on the row.

## Step 1

Resolve the peer slot.

writes: the slot on the row.

## Step 2

Send the package with agents__send_message, naming what comes back.

writes: the message and the expected return.

## Step 3

Record the package and the peer on the row.

writes: the row's link and note.
