# The wire contract

The `claude` CLI's stream-json protocol is the baseline. forge spawns an
engine binary - the certified `claude-headless` port by default, or the
`claude` CLI when something names it (an org or project `engine` key, a
thread's recorded engine, or a spawn argument) - and speaks stream-json to
it over stdio. The port is forge's built-in engine. forge's host-native
tool transport (`hostTools` in the initialize control request,
`host_tool_call` requests answered by the host) is forge's own extension
of the wire: forge declares it only to the built-in engine
(`engine = "forge"`), and the `claude` CLI does not speak it. The built-in
engine's binary must be a `claude-headless` build that speaks the seam; an
older build ignores `hostTools`, and the session then runs without forge's
host tools (see the [install page](./install.md)). forge never
re-implements the agent loop and never calls the Anthropic API directly.

What forge writes to the engine's stdin and decodes from its stdout follows
the reference CLI's stream-json wire shapes; a difference in a shape there
is a bug in forge, not a feature gap. Byte-for-byte parity with the
reference CLI - the exact JSON spelling and key order its serializer
produces - is no longer required, and forge's host-native tool seam
(`hostTools` in the initialize control request, `host_tool_call` requests
answered by the host) is the one addition to the wire.

There is no compatibility requirement in the other direction. forge-sdk
is not a port of the Python `claude-agent-sdk` and carries no
public-API parity contract with it; the two speak the same wire - the
reference CLI's stream-json contract, which the certified port replicates.

**The CLI wire is tested by forge-sdk's decode tests and the private
port repository's differential probes** (the [install page](./install.md)
names where its certified artifact comes from). forge does not keep a replay
corpus of captured CLI traces: the certified port replicates the
reference's behaviour, and the private port repository carries its own
probes that diff the two engines directly.

## The engine parity matrix

The opt-in engine parity matrix is how the two engines are compared on
this side. It spawns the same session shape and environment on
`claude` and on `claude-headless`, captures every answer forge consumes -
the init frame, context usage before and after a turn, turn usage and cost,
model resolution, streaming frame shapes, the control protocol, hook
payloads and permission asks - and diffs the two field by field. A field
that differs fails naming both values,
`rawMaxTokens: reference=1048576 port=200000`. Prompt and context token
counters are compared with a narrow tolerance the control run measured;
output-token counts only as counts both sides reported, because thinking
moves them between identical runs; context percentages within one point.
Every other value must match exactly. Turn cost and the
cache-read/cache-creation split are printed for the record rather than
compared: they move with which engine warmed the shared prompt cache first.
The matrix inherits the operator's `CLAUDE_CONFIG_DIR` (or `~/.claude`) on
purpose, so the port is judged on the commands, skills, agents and hooks the
operator actually has; the same run can green differently on another
machine. `just engine-parity-control` separates operator noise from engine
behaviour by running every check twice on `claude`: a field that differs
between two reference spawns is noise. The probe removes the transcripts its
sessions write. The matrix needs both binaries on `PATH` and burns real
tokens, so it is never part of `just check` or CI.

```bash
just engine-parity                   # the whole matrix
just engine-parity context_usage     # one check
just engine-parity-control           # reference-vs-reference noise control
```

## Shipping new wire surface

**The session socket's own contract is recorded.** A change to a
session-socket command, update, subject or snapshot field regenerates the
record with `just conformance-record-socket`, reads the diff against the
client, and keeps `socket_replay` green:

- Regenerate with `just conformance-record-socket`. The writer pins what
  the encoder currently emits, so a diff is read rather than accepted
  blindly.
- Read the diff against the client. A renamed field is a page that draws
  blank; the question the diff answers is which client read follows it.
- Keep `socket_replay` green: it replays the committed record on every
  `just check` and fails when the server's emitted shape moves without the
  record being regenerated.

The CLI wire is tested by forge-sdk's decode tests and by the private
port repository's differential probes. A new control-request subtype, message
type, hook event or tool integration owes those tests and a matching probe in
that repository (the [install page](./install.md) names its certification
record); it does not ship a capture baseline here.

## The socket's own contract

The socket `forge-server` serves is the second wire a client reads, and it
has the same failure mode one layer up: the server renames a field, every
test passes, and the page draws blank because nothing compares the two ends.

Those shapes are recorded under:

```
crates/forge-test-harness/baselines/socket/<PROTOCOL_VERSION>/{frames,chat}.json
```

They are not captures themselves: nothing here is recorded live. Both are
derived from the current code, which is why regenerating one is a deliberate
act.

**Only the current version is read.** A bump files the new record beside
the old one and leaves that one where it is: the directory is an archive of
what a server at that version emitted, and its staleness is the point - it
is what a reader consults when a client reports the older wire. So nothing
notices when a past version's record drifts, because nothing reads it, and
that is deliberate rather than a gap to close.

`frames.json` carries every variant of the five enums whose tags the socket
itself chooses - `ServerMessage`, `SessionUpdate`, `Subject`, `Command` and
`ClientMessage` - with the wire name each encodes as. The census behind it
is one list per enum expanded into both a `match` with no wildcard arm and
the names the record is built from, so a variant the server starts or stops
sending is a compile error before it is ever a failing test, and there is
no second list to drift. The client writes a `ClientMessage` tag by hand,
so a rename there is a message the server refuses rather than a page that
draws blank.

A `Message` also crosses, inside `chat_appended`, and its variant tags are
not pinned here: they are the CLI's words rather than forge's, and what
`chat.json` records of a message is the keys of the fields its variants
carry.

`chat.json` carries the key set of the `Message` shapes in the harness's
own representative sample set (`CHAT_SAMPLES` in `tests/socket_replay.rs`).
The samples cover every documented wire variant of `Message`, whose shapes
and variants are defined in `crates/forge-primitives/src/messages.rs`,
leaving out only the forward-compat `Unknown` fallback that deserialization
never produces - the system init, status, commands_changed,
compact_boundary, notification, permission_denied, vcs_state_changed,
code_change_published and hook frames; the task lifecycle (task_started,
task_updated, task_progress, task_notification) and
background_tasks_changed; thinking_tokens, turn_duration, tool_progress,
rate_limit_event, command_lifecycle and stream_event; the result and error
frames; and rich assistant and user content with their tool-use results
(the `subagent_stats` and `toolStats` fields ride the result and user
samples) - so a renamed field on one of them stops matching a name a page
reads, and the floor in `tests/socket_replay.rs` refuses a record below the
sample set's path and key counts rather than letting a dropped sample
shrink it quietly.
`frames.json` also carries the path-and-key shape of the sampled frames - the
`chat_appended` update and a `page` with one turn in it - so the paging
fields a client reads are pinned rather than declared.

**Keys and paths only, never a value.** A key that is not an identifier is
read as a map key and collapsed to its value's shape, because a model name
or a question's own text would otherwise move whenever the content moved.

Both records are rebuilt from the current code on every `just check` and
compared with the committed copy. Regenerate one deliberately:

```bash
just conformance-record-socket
```

Read the diff against the client before committing it. A field that moved
is a page that draws blank, so the question the diff answers is which
client read follows it. **Nothing reads the client for you**: the records
say what the server emits, and whether a page reads those names is a person
comparing the two against `client/src/`. The check is on the record, not on
the agreement, and a change that renames a field without touching the page
is caught here while a page that reads the wrong name is not.

**Some limits print themselves on every run.** The three subject fixtures
report what they actually pin: how many keys they carry, how many are
`null` (the key exists, nothing behind it is pinned), and how many
collections they carry empty, where an element shape is pinned nowhere at
all and a field renamed inside one is invisible to every pin in the tree.

**Others are declared rather than printed.** A payload is pinned only for
the frames sampled; the fields inside a variant nobody samples are not
pinned at all. A container's `rename_all` and any variant-level
`#[serde(rename)]` are covered for every variant, because the names are
read out of serde rather than derived from the Rust ones - but that reads
serde's DESERIALIZE side, and a client reads what serde WRITES. A split
renaming, which names a variant one way out and another way in, is
therefore invisible to the names here; the test asserts by source that no
such renaming exists in the two files carrying these enums, and in the one
carrying the chat payload.

That last check depends on serde's own unknown-variant message, which it
formats rather than contracts: the parse finds nothing if the wording
changes, and the emptiness assertion fails loudly rather than the
comparison passing against an empty set.
