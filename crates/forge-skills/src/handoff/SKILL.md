---
name: forge-handoff
description: Use when the user asks for a handoff to the next session - "do a handoff", "hand off to the next session", "write the handoff", "prep the next session", "handoff for next time". Produces the project's rolling current-state handoff document.
argument-hint: "What will the next session be used for?"
disable-model-invocation: false
---

# Handoff

Write a handoff document so a fresh agent can continue this session's work. The handoff is a
current-state document: one per project, rewritten each time, never accumulated.

## Step 1 - Memory first (REQUIRED, before any handoff text)

Complete every learning from this session into memory BEFORE writing the handoff, so the handoff
can reference them instead of restating them:

- Session learnings, traps and corrections -> the session's project memory files. If a memory
  file covers the topic, update it in place and delete superseded narration; never append an
  "update" section under the old content.
- Cross-project patterns or workarounds -> TIL files (`til/`), no need to ask.
- Update the memory index (`MEMORY.md`) in the SAME edit as any claim it points at.

A learning that exists only in the handoff is not recorded - the handoff gets rewritten, memory
persists.

## Where the handoff goes: orchestrator or thread

- **label `orchestrator`, or no forge at all** -> `handoff.md` in the project memory
  directory. The orchestrator owns it and keeps it current.
- **any other label (a forge thread)** -> `threads/<label>.md` in the same directory. A
  thread's continuity is its own resumable session and its messages to the orchestrator;
  the shared file is the orchestrator's, and a thread writing it overwrites the rolling
  state.
- **The project index is the orchestrator's as well.** `MEMORY.md` is the orchestrator's
  duty; a thread records its learnings in its own file and leaves the index alone.

## Step 2 - Write the handoff

**Location: the session's project memory directory** - the one whose `MEMORY.md` auto-loads for
this project. **The file is `handoff.md` in that directory** for an orchestrator; a thread
writes `threads/<label>.md` as the seat section says. Rewrite it in place each time. Never
write it to /tmp (invisible to a fresh session and wiped on reboot) and never into the
workspace's tracked tree (it is a generated doc; committing it pollutes git - the memory dir is
the gitignored home for exactly this).

Durable project documents - briefs, brainstorms, specs, plans, reports, decisions, mockups - do
not live here: they live under the project documents directory by `forge-document`; `handoff.md`
and `threads/` stay here in the memory directory.

A long-running multi-round thread's round hand-off report is a different document: the thread
writes it under `reports/` in the project documents directory at the end of each round, when it
reports back, for the user's review, following `forge-document`; the handoff note below stays in
the project memory directory in its own shape.

**Write the continuation the next session needs, in your own shape.** There is no set of parts
or headings to fill in. Whatever shape reads best, it has to carry:

- where things stand: what is done and verified, what is in flight, what is unchanged.
- what is in flight, with the id that names it: the board row, PR, branch or session.
- the decisions still governing the work, and why - at most five, one line each; the reasons
  that would change what a successor does, not a log of everything considered.
- what you tried that failed, and what stopped it.
- the exact next action, anchored: the repo root or worktree it starts in, the stable ids that
  name the work (epic, board row, PR, branch), and the commit hash it is pinned to.

Do not restate the branch and HEAD you are on, or any PID: a PART 1 captured at the swap is
authoritative for the branch and HEAD, and a copy written earlier is the one that goes stale.

Point at what you recorded rather than retelling it - the memory files by name, the board rows
by id, the PR numbers, the transcript. Anything the session was expected to handle and could not
finish belongs here with the reason it stopped.

Redact sensitive information (API keys, passwords, PII).

If the user passed arguments, treat them as the next session's focus and tailor the note
accordingly.

## Step 3 - Index

Add or update the `handoff.md` line in the project memory's `MEMORY.md` in the same pass. The
line leads with a status token (SHIPPED / IN FLIGHT / BLOCKED) plus a one-line hook - the index
line is what the next session actually sees; the file is only reachable through it.

A thread writes no index line: its file is its own seat's, reached by the thread itself.

## Forge: hand over and exit

When forge hands the seat over, these steps sit on top of the ones above.

**Capture the live state.** Before writing the note, account for what this session started and
what it is handing over, so the successor knows what to resume and how:

- every other live thread, from `agents__list`, by label and slot - a live thread takes
  `agents__send_message`; a failed one is the orchestrator's to spawn again with
  `agents__spawn`, reusing the charter `agents__list` reports with `include_charter: true`
  (the failed thread's spawn-time copy - the list keeps its row; if an `agents__update` ran
  since then, the revised text is that call's `charter` argument in the transcript that ran
  it, yours or an earlier orchestrator's, found by the thread's label) - try
  `resume_session: true` first; a session with no transcript is refused
  without spawning and the refusal names the fresh route, so re-issue without
  `resume_session`, restating the `cwd` and `engine` the failed spawn used; `agents__list`
  shows neither, so record the `cwd` and `engine` of every thread this session spawned whose
  spawn named either, in this note when you know them, and say when you cannot know; a
  restarting one is already being healed, so wait for its next attempt;
- every subagent this session dispatched, by its task and where its transcript lives - a
  subagent cannot be resumed: the swap kills it. Name the task and transcript so the successor
  re-dispatches the work; when the transcript is gone, say so - there is nothing to re-dispatch
  from;
- every running background command or monitor, by the command and where its output goes - the
  swap stops it too, so name where it got to and how to restart it;
- the live crons, from `cron__list` - check the schedule so you know what is running and point
  at it; do not restate the list. Each fires on its own;
- the open board rows this session owns or is still running, from `tasks__list` - check the
  board so you know what is open and point at it; do not restate the list. A reserved row is
  the user's pick; a row the successor owns is its to continue, and a waiting one names what it
  waits on; an unowned pending row takes `tasks__claim`; an unowned row past pending is taken
  with `tasks__update`; a row another seat holds is that seat's to move;
- every worktree this session created, from `git worktree list`, by path and branch - a thread
  successor cannot enter one, so name the path to read from or the move the successor can make.

**Durable state hands over; the session's own children stop.** Threads, crons, board rows and the
on-disk worktree outlive the swap and belong to the successor. Subagents, background commands
and monitors are the session's own children: the swap stops them, so name where each got to and
how to restart it. When a subagent's transcript is gone, or a command's output is gone, say so:
the successor cannot pick up where it stopped.

**Verify before you wait.** A registry row can outlive its process. Check `agents__list` before
the successor waits on any thread the note names.

**Leave nothing unfinished unrecorded.** List what this session was expected to handle and could
not finish in this turn - a blocked ask, a deferred fix, a call that was refused, a question left
open - with the reason it stopped and where its context lives. The next session starts exactly
where this one stopped; anything left out is lost when the turn ends.

**Keep the note within the brief's limit.** Step 2's shape is the instruction; the guard against
forge's trim is 400 words. Forge keeps at most 5,000 characters of the note as it renders and
drops the tail, and the exact next action and the live children are written last, so a note
over that limit loses them first.

**Exit through the tool.** Forge takes the note as you wrote it - there are no headings to fill
in, and your Step 2 document is the note. Write it where the seat section and Step 2 say, then
pass the same text to
`agents__handoff` as `brief` as the turn's last act. Memory first, then hand over what is
running, then the note. Do not call `agents__handoff` for any other reason - a handoff starts at
`/forge-handoff` or at the automatic trigger (fill or compaction).
