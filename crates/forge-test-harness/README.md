# forge-test-harness

Wire-conformance harness for forge, covering two subjects:

- **`socket_replay`** - the session socket's recorded contract: the
  contract is rebuilt from the server's own types and compared with the
  committed records under `baselines/socket/<PROTOCOL_VERSION>/`.
- **`engine_parity`** - the `claude` CLI and the `claude-headless` port,
  driven through the same argv and compared.

**Not a library consumers use.** Dev tooling only.

The CLI wire forge-sdk speaks is tested by forge-sdk's own decode tests,
and the private port repository carries its own differential probes. The
harness no longer keeps a replay corpus of captured CLI traces.

## The socket contract record

`socket_replay` pins what the server emits on the session socket. Two axes,
and they fail differently:

- **The frame census** is one list per enum (`ServerMessage`, `Subject`,
  `Command`, `SessionUpdate`, `ClientMessage`), expanded into both a
  `match` with no wildcard arm and the names the record is built from. A
  variant added, removed or renamed is a compile error before it is ever a
  failing test.
- **The field record** is a path-and-key walk over encoded values, sampled
  from frames the harness builds. A renamed field moves a line in
  `chat.json` or `frames.json`.

The records live under `baselines/socket/<PROTOCOL_VERSION>/`: `frames.json`
(payload shapes and variant names) and `chat.json` (the `Message` field
surface the chat fold reads, sampled from the harness's `CHAT_SAMPLES`).
The protocol number comes from the server's own `PROTOCOL_VERSION`; the
record file itself carries no version, only the directory name does.

**Regenerating the record is deliberate.** Run
`just conformance-record-socket`, then READ the diff against the client
before committing it: what the writer emits is what the encoder currently
sends, and a record generated blind pins a wrong shape exactly as well as a
right one. A field that moved is a page that draws blank, so the question
the diff answers is "which client read follows this", not "does this look
plausible".

## The engine parity matrix

`engine_parity` runs the same session shape and environment on `claude` and
on the certified `claude-headless` port, projects the captured answer into a
JSON value, and diffs the two values field by field. It is opted into with
`#[ignore]` and the `just engine-parity` recipes: it needs both binaries on
`PATH` and a real model call, so it is never part of `just check` or CI.

`just engine-parity-control` runs every check twice on `claude`; a field
that differs between two reference captures is operator noise (cache
warmth, model sampling, the invoking config) rather than a port finding.

## Running

```bash
# The socket-contract replay and the harness tests (offline, always safe):
just conformance

# Regenerate the socket contract record from the current code:
just conformance-record-socket

# Opt-in live parity matrix against the certified claude-headless port:
just engine-parity

# Reference-vs-reference control for the parity matrix:
just engine-parity-control
```

`just conformance` runs `RUSTFLAGS="-D warnings" cargo nextest run -p
forge-test-harness`, which covers `socket_replay`, the offline
`sdk_scenarios_malformed_line` tests, and leaves the ignored
`engine_parity` tests out.

## Directory layout

```
crates/forge-test-harness/
├── Cargo.toml                       # workspace member, not published
├── README.md                        # this file
├── src/
│   ├── lib.rs                       # module exports
│   └── engine_parity.rs             # CLI-vs-port differential runner
├── baselines/
│   └── socket/<PROTOCOL_VERSION>/   # the session socket contract record
│       ├── frames.json
│       └── chat.json
└── tests/
    ├── socket_replay.rs             # server socket contract record + replay
    ├── engine_parity.rs             # opt-in port differential scenarios
    └── sdk_scenarios_malformed_line.rs  # offline corrupt-line decode scenario
```
