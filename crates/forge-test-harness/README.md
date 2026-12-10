# forge-test-harness

Wire-conformance harness for forge, one subject per wire:

- **`sdk_wire`** - forge-sdk ↔ `claude` CLI stream-json.
- **`socket_replay`** - the server's socket contract, recorded from its own
  fixtures and replayed against the types that emit them.
- **`engine_parity`** - the `claude` CLI and the `claude-headless` port,
  driven through the same argv and compared.

Ships scenarios + committed baselines + replay tests that run on every
`cargo nextest run`. Live capture is opt-in via
`FORGE_WIRE_CAPTURE=1`.

**Not a library consumers use.** Dev tooling only.

## The model

forge-sdk is **pinned to a specific `claude` CLI version at any time**
(see `PINNED_CLI_VERSION` in `src/sdk_wire.rs`). The harness is the contract
between forge-sdk and that CLI version. When Anthropic ships a new CLI
version, we run the upgrade ritual:

1. Run the full harness against the new CLI version.
2. Diff the captured traces against the committed baselines.
3. If green: bump the pinned version, recommit baselines, done.
4. If not: fix the divergences in forge-sdk, then bump.

## Two test modes per scenario

Every scenario has two halves:

### Replay mode (default, runs on every `cargo test` / `just check`)

Loads the committed baseline trace for the scenario from
`baselines/sdk/<pinned-version>/<scenario>.jsonl`, feeds every inbound line
through `forge_sdk::transport::codec::decode_dispatch`, asserts:

- Every line decodes.
- No `DecodedLine::Unknown` variants seen (unless explicitly expected).
- No `ControlRequestKind::Unknown` variants seen.

Runs offline. No API cost. Guards against decoder regressions in
forge-sdk itself.

### Live capture mode (opt-in via `FORGE_WIRE_CAPTURE=1`)

Spawns the real `claude` binary with the scenario's options, drives
forge-sdk through the prompt/response flow, records every stdin/stdout
line to `target/wire-traces/capture-<scenario>-<ts>.jsonl`. **A drop-in
binary can take `claude`'s place for the whole suite**: set
`FORGE_WIRE_BINARY=claude-headless` (or any binary speaking the same
argv/stdin) and every live scenario spawns it; the mode prints the
resolved binary per scenario, so an empty or unset value shows as
`claude` in the run's output rather than passing silently, and a
misspelt name fails the spawn with that line naming what it looked for.
Then:

1. Asserts the run succeeded end-to-end (no panics, Result frame seen).
2. Verifies every captured inbound line decodes cleanly.
3. If you want, the fresh capture can be promoted into the committed
   baseline with `cp target/wire-traces/capture-*.jsonl
   crates/forge-test-harness/baselines/sdk/<version>/<scenario>.jsonl`.

Burns real API tokens. Runs only when you explicitly enable it. Used
to capture fresh baselines when the pinned CLI version bumps, or to
validate that forge-sdk is still wire-compatible against the live
binary.

A dump written under `capture-*` is redacted; `diag-*` is not. That
split is deliberate - the promotion glob above only reaches `capture-*`,
and a failure dump keeps the real cwd because that is what you read it
for. Never promote a `diag-*` file.

### Redacting a capture

`tests/sdk_capture_hygiene.rs` asserts every committed capture is a
fixed point of `session_redact::WireRedactor` - redacting it again
changes nothing - and that every user frame carries only top-level keys
from `WIRE_USER_FRAME_KEYS`, the allowlist read from the pinned binary's
own emitters for one and from the transform for `is_virtual`. Three ways
to satisfy it:

- **Baselines** are redacted on the way out of `TraceLog::to_jsonl`, so
  a `capture-*` file promoted per the step above is already clean.
- **Reference captures** under
  `.claude/skills/claude-cli-upgrade/reference-captures/` are a raw
  shell redirect of `claude --print`, so nothing redacts them on the way
  in. Regenerate them via the `claude-cli-upgrade` skill, then run them
  through the redactor before committing:

  ```bash
  cargo run -p forge-test-harness --example sdk_reredact_capture -- \
    .claude/skills/claude-cli-upgrade/reference-captures
  ```
- **A capture that legitimately gains a wire key** needs an edit to
  `WIRE_USER_FRAME_KEYS` in the test. It is an allowlist read from the
  pinned binary's own emitters for a user frame, so a key outside it
  fails the gate by name rather than passing quietly.

The same command brings an existing capture up to a redaction rule added
after it was captured, which is the case the gate cannot fix for you: it
reports disagreement between corpus and rules without saying which side
is stale. Pass `--check` to see what would change without writing.

A fixed-point gate can only ever check that a capture agrees with the
rules in `session_redact`, so its reach is exactly theirs; the key
allowlist is the other half, bounded from outside by the wire's own key
set, which is why it can refuse a name the rules never knew. Read that
module's own account of what its spelling rules do not cover before
committing a fresh capture, and prefer a rule that replaces a whole
field over one that recognises a spelling.

## Running

```bash
# Replay mode - offline, always safe:
cargo nextest run -p forge-test-harness

# Live capture - burns tokens:
FORGE_WIRE_CAPTURE=1 cargo nextest run -p forge-test-harness \
  --no-capture --run-ignored all

# Single live scenario (or `just conformance-capture-sdk <test>`).
# --no-tests=fail so a typo in the name cannot look like a capture:
FORGE_WIRE_CAPTURE=1 cargo nextest run -p forge-test-harness \
  --no-capture --run-ignored only --no-tests=fail wire_capture_trivial_prompt
```

## Adding a new scenario

1. Write a live-capture test in `tests/sdk_scenarios_<name>.rs`
   following the pattern in `tests/sdk_scenarios_bash_tool.rs`:
   - `#[tokio::test] #[ignore]`, gated on `FORGE_WIRE_CAPTURE`.
   - Build `Options` with `OptionsBuilder` and pass it to
     `run_live_scenario(scenario, options, drive)`, which installs the
     recording tees (see `tests/sdk_scenarios_bash_tool.rs`). A scenario
     needing its own spawn or drain tees with
     `attach_recording(OptionsBuilder...)` and drives `Client::spawn`
     itself (see `tests/sdk_wire_conformance.rs`).
   - The trace lands in `target/wire-traces/`.
2. Run it with `FORGE_WIRE_CAPTURE=1` - this produces the capture.
3. Copy the capture into `baselines/sdk/<version>/<scenario>.jsonl`.
4. The always-on `sdk_replay.rs::all_baselines_decode_cleanly` test
   picks up the new baseline automatically.
5. Commit the test + baseline.

## Directory layout

The files name the subject they serve: `sdk_` for the CLI wire, `socket_`
for the server socket record, and `engine_parity` for the port
differential.

```
crates/forge-test-harness/
├── Cargo.toml                          # workspace member, not published
├── README.md                           # this file
├── src/
│   ├── lib.rs                          # re-exports
│   ├── engine_parity.rs                # CLI-vs-port differential runner
│   ├── sdk_wire.rs                     # TraceLog, attach_recording,
│   │                                   # run_live_scenario, decode_all_inbound,
│   │                                   # baseline loader, PINNED_CLI_VERSION
│   └── sdk_wire/
│       └── session_redact.rs           # persistence -> wire transform + redaction
├── examples/
│   ├── sdk_redact_session.rs           # session .jsonl -> committed baseline
│   └── sdk_reredact_capture.rs         # re-redact a committed capture in place
├── baselines/
│   ├── sdk/<PINNED_CLI_VERSION>/       # pinned CLI version at capture time
│   │   ├── <scenario>.jsonl            # one per scenario
│   │   └── legacy-surface/             # the parent scenarios this corpus could capture
│   └── socket/                         # the server socket record, per protocol version
└── tests/
    ├── sdk_replay.rs                   # always-on decode test across every baseline
    ├── sdk_capture_hygiene.rs          # committed captures are a redactor fixed point
    ├── sdk_wire_conformance.rs         # trivial smoke
    ├── sdk_real_session_probe.rs       # opt-in decode probe over on-disk sessions
    ├── socket_replay.rs                # server socket contract record + replay
    ├── engine_parity.rs                # opt-in port differential scenarios
    └── sdk_scenarios_*.rs              # one file per live-capture scenario
```

`ls crates/forge-test-harness/tests/` is the current scenario list; it
moves too often to enumerate here.

## Real-session probe

The harness also ships an opt-in decoder probe against Claude Code's
on-disk session files
(`$CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl`). These use
a persistence-format superset of stream-json; the
`session_redact::transform_persistence_line` helper rewrites each line
into wire shape + scrubs PII, then the probe feeds everything through
the decoder. Workflow journals
(`<session-id>/subagents/workflows/<wf-id>/journal.jsonl`) share the
`.jsonl` extension but are not session transcripts; the probe skips
them and reports the count it skipped.

Run it against your own recorded sessions, pointing at whichever
config dir holds them (`$CLAUDE_CONFIG_DIR`, else `~/.claude`). Point
it at one project, not the whole `projects` dir: a full tree is
minutes of work, and nextest's default 120s test timeout kills the
probe before it reports.

```bash
FORGE_REAL_SESSIONS="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/<slug>" \
  cargo nextest run -p forge-test-harness --no-capture \
  real_session_decode_probe
```

Nothing is persisted - failures surface as stderr lines and a panic.
This is how the `document` content-block gap that forced the
`ContentBlock::Unknown` forward-compat variant was surfaced.

To produce a redacted, **committed** baseline from a specific
session:

```bash
cargo run -p forge-test-harness --example sdk_redact_session -- \
  "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/<slug>/<session>.jsonl" \
  crates/forge-test-harness/baselines/sdk/<PINNED_CLI_VERSION>/real_session_<name>.jsonl
```

The committed `real_session_*` baselines live under the pinned CLI
version's directory, regenerated at each upgrade: `sample`, `image` and
`pdf` from fresh multi-turn sessions (media block, tool round, stop-hook
summary), and `redacted_thinking` from a real session carrying
OpenRouter's deferred-tools block, its payload stubbed by the session
redactor.

## Coverage map (wire surfaces vs. scenarios)

| Wire surface                                | Captured by                                 |
|---------------------------------------------|---------------------------------------------|
| `system/init`                               | all                                         |
| `system/hook_started` + `hook_response`     | all (SessionStart fires from user profile)  |
| `system:status`                             | compact, stream_event                       |
| `system:compact_boundary`                   | compact                                     |
| `system/vcs_state_changed`                  | vcs_state_changed                           |
| `system/code_change_published`              | code_change_published                       |
| `system:task_started` / `task_progress` / `task_notification` / `task_updated` | subagent, stop_task, subagent_stop_hook |
| `assistant` (text)                          | all                                         |
| `assistant` (`tool_use`)                    | bash_tool, pretooluse_hook, post_tool_use_hook, post_tool_use_failure_hook, in_process_mcp, subagent, stop_task |
| `assistant` (`thinking`)                    | subagent                                    |
| `assistant` (`redacted_thinking`)           | real_session_redacted_thinking              |
| `user` (text)                               | all                                         |
| `user` (`tool_result`)                      | bash_tool, pretooluse_hook, in_process_mcp  |
| `rate_limit_event`                          | all                                         |
| `stream_event`                              | stream_event                                |
| `result: success`                           | all non-error scenarios                     |
| `result: error_during_execution`            | interrupt                                   |
| `control_request: initialize` (out)         | all                                         |
| `control_request: hook_callback` (in)       | every hook scenario                         |
| `control_request: mcp_message` (in)         | in_process_mcp                              |
| `control_request: mcp_status` (out)         | mcp_status, mcp_reconnect, mcp_toggle       |
| `control_request: get_context_usage` (out)  | context_usage                               |
| `control_request: set_permission_mode` (out)| set_permission_mode                         |
| `control_request: set_model` (out)          | set_model                                   |
| `control_request: mcp_reconnect` (out)      | mcp_reconnect                               |
| `control_request: mcp_toggle` (out)         | mcp_toggle                                  |
| `control_request: stop_task` (out)          | stop_task                                   |
| `control_request: interrupt` (out)          | interrupt                                   |
| `control_request: can_use_tool` (in)        | permission_deny                             |
| `control_cancel_request` (in)               | control_cancel                              |
| `control_response: success` (in)            | all                                         |
| `control_response: deny` (out, `behavior`)  | permission_deny                             |
| Multi-turn / session continuity             | multi_turn                                  |

**Remaining gaps** (genuinely unreachable without custom CLI behaviour):

| Gap                               | Reason                                      |
|-----------------------------------|---------------------------------------------|
| `error` message variant           | CLI emits this only on fatal transport failures that are hard to simulate in a healthy session |

## Upgrade ritual (when claude CLI bumps)

1. Update `PINNED_CLI_VERSION` in `src/sdk_wire.rs`.
2. Create `baselines/<new-version>/`.
3. Run every live-capture test once with `FORGE_WIRE_CAPTURE=1`.
4. For each scenario, diff the new capture against the old baseline.
5. Investigate any new frames / types / subtypes.
6. If forge-sdk needs changes to handle them, ship those first.
7. Commit new baselines + `PINNED_CLI_VERSION` bump + any fixes
   together.
8. Delete the old `baselines/<old-version>/` directory.
