# Claude CLI upgrade check

This skill verifies forge stays compatible with the `claude` CLI after an upstream version bump. It catches two failure classes:

1. **Decoder drift** - the new CLI emits stream-json shapes (tool names, event subtypes, fields) that forge-sdk doesn't yet decode, producing `DecodedLine::Unknown` or decode errors. Sessions render incorrectly or break silently.
2. **Tool surface drift** - the new CLI adds or removes tool primitives (e.g. `TodoWrite` → `TaskCreate/Update/List/Get` in 2.1.156) that the tool family table (`crates/forge-server/src/family.rs`) and the client's chat renderers special-case. User-visible features silently regress.

The goal state: harness's `PINNED_CLI_VERSION` bumped to the new version, all sdk replay scenarios pass against fresh baselines, and any drift is either decoded or explicitly accepted with rationale.

## When to invoke

- After `brew upgrade claude-code` (or any other claude binary upgrade).
- When `claude --version` differs from `PINNED_CLI_VERSION` in `crates/forge-test-harness/src/sdk_wire.rs`.
- Before tagging a forge release - the pre-release wire integrity check.
- After a user reports forge behaves visibly differently than native on the wire OR a feature stopped rendering (renderer-side surface change).
- Periodically (monthly) as a drift check - Anthropic ships CLI updates frequently enough that 2-3 versions can stack up between explicit invocations.

## Pre-flight (agent runs)

Confirm the version delta and inspect the gap.

```bash
# 1. What's currently installed?
claude --version

# 2. What's the harness pinned to?
grep -n "PINNED_CLI_VERSION" crates/forge-test-harness/src/sdk_wire.rs

# 3. What baseline directories exist? (anything other than the pinned
#    version is leftover - note it for cleanup but don't delete yet.)
ls crates/forge-test-harness/baselines/sdk/
```

If installed == pinned: nothing to do. Skill exits clean.

If installed > pinned: continue with the workflow below. Report the delta so the user can see what they're about to verify.

## Phase 1: Tool surface diff (agent runs)

Probe the new CLI's init event for the representative models forge supports. Compare tool sets to spot adds/removes the tool family table and the client's renderers need to handle.

```bash
mkdir -p /tmp/forge-cli-upgrade-check

# Probe each representative model. Capture init events to disk.
for MODEL in claude-opus-4-7 claude-opus-4-8 claude-haiku-4-5-20251001; do
  echo "hi" | claude --print --output-format stream-json --verbose \
    --model "$MODEL" 2>&1 \
    > "/tmp/forge-cli-upgrade-check/init-${MODEL}.jsonl" || true
done

# Extract + diff tool sets.
python3 << 'PYEOF'
import json, os, glob
results = {}
for path in sorted(glob.glob('/tmp/forge-cli-upgrade-check/init-*.jsonl')):
    label = os.path.basename(path).removeprefix('init-').removesuffix('.jsonl')
    with open(path) as f:
        for line in f:
            line = line.strip()
            if not line: continue
            try:
                d = json.loads(line)
            except Exception:
                continue
            if d.get('type') == 'system' and d.get('subtype') == 'init':
                results[label] = {
                    'cli_version': d.get('claude_code_version'),
                    'model': d.get('model'),
                    'tools': sorted(d.get('tools', [])),
                }
                break

# Pretty-print + union/intersection
all_tools = set()
for r in results.values():
    all_tools |= set(r['tools'])
common = set.intersection(*(set(r['tools']) for r in results.values()))
for label, r in results.items():
    only_here = set(r['tools']) - common
    print(f"{label}: cli={r['cli_version']} tools={len(r['tools'])} model_specific={sorted(only_here) or '(none)'}")
print(f"\nUnion across models: {sorted(all_tools)}")
print(f"Common across models: {sorted(common)}")
PYEOF
```

Compare the output against the previously-known tool set (search `crates/forge-server/src/family.rs` for the matches on tool names). Flag:

- **New tool names** the family table has no row for yet. A generic row draws them plainly until one lands; file an issue per cluster.
- **Removed tool names** the renderer still special-cases. Dead code; mark for cleanup.
- **Same tool names but different `tool_input` shape** - only visible by capturing a real session and diffing. Phase 4 covers it.

### Scenario coverage audit (sub-step of Phase 1)

The baseline regeneration in Phase 4 only refreshes scenarios that already exist under `crates/forge-test-harness/tests/sdk_scenarios_*.rs`. New tools the CLI gained since the last upgrade have no scenario, so wire-shape changes for them go undetected.

```bash
# List current scenarios + the primary tool each exercises.
for f in crates/forge-test-harness/tests/sdk_scenarios_*.rs; do
  name=$(basename "$f" .rs | sed 's/sdk_scenarios_//')
  tools=$(grep -h "allowed_tools" "$f" 2>/dev/null | head -1 | sed 's/^[[:space:]]*//')
  echo "[$name] $tools"
done
```

Cross-reference against the Phase 1 tool union. For each tool in the union with NO matching scenario, decide:

- **High-signal wire surface** (new tool family with rich `tool_input` shape): file an issue for a follow-up scenario PR. Not a blocker for the upgrade - additive coverage. Check `REPLACED_CLI_TOOLS` (`crates/forge-workspace/src/spawn.rs`) first: a tool forge deliberately blocks is not a gap to render.
- **Generic / low-shape tool** (e.g. ToolSearch which is a single-arg lookup): low priority; may not need a scenario.
- **Removed tool** (was covered, no longer in the union): retire the scenario file + delete its baseline.

The upgrade PR lands without these new scenarios; they ship as separate follow-up PRs over time. The skill flags the gap so it can be prioritised.

## Phase 2: Decoder sanity against OLD baselines (agent runs)

Run the existing replay test suite while `PINNED_CLI_VERSION` still points at the OLD version. This confirms nothing regressed in the decoder against the previously-captured baselines before we touch anything.

```bash
cargo nextest run -p forge-test-harness --test sdk_replay 2>&1 | tail -30
```

If any scenario FAILs against its existing baseline, the decoder lost ground - investigate before regenerating. Otherwise proceed to bump + capture.

## Phase 3: Bump `PINNED_CLI_VERSION` (agent runs)

**Order matters here.** `baseline_dir()` resolves to `baselines/sdk/<PINNED_CLI_VERSION>/` via the compile-time constant in `crates/forge-test-harness/src/sdk_wire.rs`. If capture runs while PINNED is still the OLD version, captures land in the OLD directory and silently overwrite the existing baselines - destroying the comparison reference. Bump first, capture second.

The OLD baseline directory stays on disk (it's already committed). The bumped constant just makes the harness write to a fresh NEW dir.

```bash
OLD_VERSION=$(grep -oP 'PINNED_CLI_VERSION: &str = "\K[^"]+' crates/forge-test-harness/src/sdk_wire.rs)
NEW_VERSION=$(claude --version | awk '{print $1}')
echo "Bumping ${OLD_VERSION} -> ${NEW_VERSION}"

sed -i.bak "s/PINNED_CLI_VERSION: &str = \".*\"/PINNED_CLI_VERSION: &str = \"${NEW_VERSION}\"/" \
  crates/forge-test-harness/src/sdk_wire.rs
rm crates/forge-test-harness/src/sdk_wire.rs.bak

# Confirm the bump landed and OLD baselines are still on disk.
grep PINNED_CLI_VERSION crates/forge-test-harness/src/sdk_wire.rs
ls "crates/forge-test-harness/baselines/sdk/${OLD_VERSION}/" | wc -l
```

DO NOT run `cargo nextest run --test sdk_replay` here. It will panic - the harness expects `baselines/sdk/<NEW_VERSION>/<scenario>.jsonl` to exist, and we haven't captured them yet. The replay against new baselines comes in Phase 5.

## Phase 4: Baseline regeneration (agent runs)

Re-capture every scenario against the new CLI binary. With PINNED now pointing at NEW_VERSION, captures land in the fresh `baselines/sdk/<NEW_VERSION>/` directory; the OLD directory remains untouched for diffing.

**The capture inherits the invoking session's environment.** The harness
spawns `claude` as a child, so ambient routing, auth and model selection
flow straight into the corpus. A session running through a proxy
(OpenRouter, z-ai) captures THAT model's surface, and the CLI tailors its
tool surface per model, so two recognized models can differ from each
other as well as from an unrecognized one.

Three things must be pinned, and all are load-bearing:

- **The routing.** A `CLAUDE_CODE_OAUTH_TOKEN` with the proxy vars unset,
  and `ANTHROPIC_MODEL` set to the model the previous corpus used, so the
  diff isolates the CLI's version delta. The model is held constant only
  to make that readable.
- **The feature-flag lever, and the tool surface.** The CLI advertises
  some tools only while its GrowthBook gate reads true - `Monitor` sits
  behind `tengu_amber_sentinel`, default off - and
  `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` (set in forge.toml `[env]`,
  so it rides into every forge-spawned session) puts the CLI in its
  "essential-traffic" mode, where GrowthBook is never initialized and
  every gate reads its default. Measured at 2.1.280: with the variable
  set the captured surface is 21 tools with no Monitor and the monitor
  scenario records a Bash improvisation; unset, Monitor is advertised and
  the scenario records the real thing. Unset it for the capture.
- **The config dir, and the memory lever.** Point `CLAUDE_CONFIG_DIR` at a
  scratch directory, or the machine's plugins, skills, hooks and MCP
  servers ride into every init frame and the corpus can no longer separate
  the CLI's drift from the capture machine's. Measured on the 2.1.280
  upgrade: capturing against the ambient dir put a user-scope skill's body
  and a third-party plugin's prose into 89 of 89 files.

  A scratch config dir is NOT enough on its own, and neither is a scratch
  `$HOME`. Both were probed and both fail. The CLI reads the user's global
  `~/.claude/CLAUDE.md` from the real home, and `CLAUDE_CONFIG_DIR` is not
  consulted for user memory at all: a `CLAUDE.md` written into the scratch
  config dir is ignored, and so is a scratch `$HOME` holding its own
  `.claude/CLAUDE.md`, with the session reporting the real global file's
  heading in both cases. A spawned session asked for its home directory
  answers the real one even under `env HOME=...`, so the binary does not
  take home from `$HOME` either.

  The lever is `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1`. Against the same control
  that reports the real global heading, setting it makes the session report
  no user memory at all. Set it in the capture env alongside the scratch
  config dir.

  This matters most on a repo that publishes the corpus. Without the lever,
  a compaction summary reproduced the private global rules verbatim, and the
  legacy corpus leaked them through the model's thinking. A redaction rule
  cannot be the fix, because the leak travels as model prose rather than
  through a redacted field, and the redactor has to stay a fixed point on a
  machine that never had this `~/.claude`.

  Give the scratch config a `SessionStart` hook and a `Stop` hook, or three
  typed variants lose their only coverage: `hook_started`, `hook_progress`
  and `hook_response` all come from settings hooks, so a hermetic config
  with no hooks empties them. A bare `echo` does not produce
  `hook_progress`; it appears for a hook that writes output progressively.

**The ritual is dual-corpus.** The CLI tailors its surface by model
recognition, so every upgrade captures and commits BOTH surfaces:

- **Recognized-model corpus** -> `baselines/sdk/<NEW_VERSION>/`:
  captured with the pinned env (OAuth + `ANTHROPIC_MODEL` set to the
  model the previous corpus used).
- **Legacy-surface corpus** -> `baselines/sdk/<NEW_VERSION>/legacy-surface/`:
  captured with the ambient routing, so the model id is one the CLI does
  not recognize. This is the surface a proxy-backed forge account gets.
  It is NOT necessarily a superset of the recognized one - at 2.1.280 it
  is a strict subset - so measure both before describing the difference
  rather than assuming the old "legacy keeps the full surface" story.
  Promote with `cp target/wire-traces/capture-<scenario>-<ts>.jsonl \
  crates/forge-test-harness/baselines/sdk/<NEW_VERSION>/legacy-surface/<scenario>.jsonl`.

Diff and replay BOTH (replay runs `all_baselines_decode_cleanly` and
`all_legacy_baselines_decode_cleanly`), classification-scan both, and
the PR documents both tool surfaces.

### Real-session fixtures (regenerate each upgrade)

`real_session_sample`, `real_session_image`, `real_session_pdf` and
`real_session_redacted_thinking` are NOT capture-produced. They are
redacted on-disk session transcripts, produced with the
`sdk_redact_session` example, and they are regenerated at every upgrade -
they are the only coverage for the `image` and `document` content blocks
and, in `real_session_redacted_thinking`, for the `redacted_thinking`
block: that one comes from a busyblocks session carrying OpenRouter's
deferred-tools envelope, with the payload stubbed by the session
redactor. The regeneration before the 2.1.280 one is what surfaced
`hookInfos` entries arriving without `durationMs`, which is why that
field is optional end to end.

Each fixture is a multi-turn session: turn 1 carries the media block (or
none, for `sample`) plus a `Write` round. Nothing else supplies the
`stop_hook_summary` frame: under an ambient config dir the machine's own
settings hooks did, and a scratch one has none, so give the scratch
settings a succeeding Stop hook or that frame is simply absent. There is
no committed generator; the recipe is:

1. Spawn a session with a pinned id so the persisted path is known -
   `OptionsBuilder::session_id`, `AcceptEdits`, `allowed_tools(["Write"])`,
   `max_turns` of 8 or so. A scratch `examples/` driver works; the
   `user_message_blocks` scenario is the starting point, since
   `Client::send_user_message_with_content` is what puts an `image` or
   `document` block in the user message.
2. Send turn 1 (media block plus "write a file"), drain to `Result`, then
   send a second turn and drain again.
3. Redact the persisted session over the fixture:
   `cargo run -p forge-test-harness --example sdk_redact_session -- \
   "$CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl" \
   crates/forge-test-harness/baselines/sdk/<PINNED_CLI_VERSION>/real_session_<name>.jsonl`
4. Replay both corpora and run `sdk_capture_hygiene`.

Do not delete the directory instead of regenerating it: doing so silently
drops image and document coverage, and the replay tests stay green.

### The socket's chat record follows the baselines

`crates/forge-test-harness/baselines/socket/<PROTOCOL_VERSION>/chat.json`
is not a capture. It is walked off the SDK baselines just regenerated - the
key set of every `Message` they carry - so a recapture that moves a field
reddens `socket_replay` with no server change behind it. That is the record
working: the CLI moved and the socket re-sends what the CLI sent.

Regenerate it in the same pass, and read the diff rather than only
committing it, because a key that moved here is a client fold that stopped
matching:

```
just conformance-record-socket
```

**Both records move on a bump, `frames.json` included.** It is not only a
census of the enums: one section carries the path-and-key shape of a
sampled `chat_appended`, taken from the first decodable `Message` in the
baselines, so a recapture that changes which scenario sorts first rewrites
that section with no code change. Expect both to diff and read both.

### Reference captures are deliberately out of scope

`reference-captures/` holds raw `claude --print` probes of individual tool
families, captured by hand and not regenerated since CLI 2.1.156 (one
hook-envelope file in the directory is newer, at 2.1.220). They are a
design aid for the client's surfaces, not wire-conformance baselines, and
this upgrade does NOT regenerate them. Hand-nudged probes are a different kind of work from
a version bump and should not ride along with one. Regenerate them in a
PR of their own when a tool family's shape actually needs re-checking.

```bash
# Capture all scenarios fresh. FORGE_WIRE_CAPTURE=1 tells the harness
# to write captures rather than replay-and-compare. -P capture lifts
# nextest's 120s default terminate: CLI shutdown after stdin close can
# linger past a minute (2.1.263), which is not a hang.
# Run twice: once with the pinned env, once with the ambient env.
FORGE_WIRE_CAPTURE=1 cargo nextest run -p forge-test-harness \
  --no-capture --run-ignored only -P capture 2>&1 | tee /tmp/forge-cli-upgrade-check/capture.log

# Confirm the new dir exists with a baseline per scenario.
NEW_VERSION=$(grep -oP 'PINNED_CLI_VERSION: &str = "\K[^"]+' crates/forge-test-harness/src/sdk_wire.rs)
ls "crates/forge-test-harness/baselines/sdk/${NEW_VERSION}/" 2>&1 | wc -l
```

Diff old vs new baselines to surface wire changes:

```bash
OLD_VERSION=$(ls crates/forge-test-harness/baselines/sdk/ | grep -v "^${NEW_VERSION}$" | head -1)

for new in crates/forge-test-harness/baselines/sdk/${NEW_VERSION}/*.jsonl; do
  name=$(basename "$new")
  old="crates/forge-test-harness/baselines/sdk/${OLD_VERSION}/${name}"
  if [ ! -f "$old" ]; then
    echo "NEW scenario (no old baseline): $name"
    continue
  fi
  # JSON-aware diff: extract event types per line, compare type-sets.
  python3 -c "
import json, sys
def types(p):
    out = []
    with open(p) as f:
        for line in f:
            line=line.strip()
            if not line: continue
            try:
                d = json.loads(line)
                out.append((d.get('type'), d.get('subtype')))
            except Exception:
                out.append(('non-json', None))
    return out
old, new = types('$old'), types('$new')
old_set, new_set = set(old), set(new)
removed = old_set - new_set
added = new_set - old_set
if removed or added:
    print(f'=== ${name}: line_delta={len(new)-len(old):+d} removed_types={sorted(removed)} added_types={sorted(added)}')
"
done
```

For each scenario with deltas:

- **Added type/subtype** - new wire shape the decoder needs to handle. Replay (Phase 5 below) reports it either way: a subtype that only parses because it fell through to a generic bucket is listed as unmodelled rather than counted as a plain message. Extend the decoder, or add it to `EXPECTED_GENERIC_SYSTEM_SUBTYPES` if staying generic is the deliberate choice.
- **Removed type/subtype** - Anthropic dropped a shape. Check forge for code paths that depend on it; mark dead.
- **Same types but different counts** - usually a per-session-volume difference, not a wire change. Spot-check.

## Phase 5: Replay against NEW baselines (agent runs)

Now that fresh baselines exist under the bumped `PINNED_CLI_VERSION`, run the replay test to confirm the decoder parses every line cleanly.

```bash
cargo nextest run -p forge-test-harness --test sdk_replay 2>&1 | tail -30
```

If any scenario FAILs: the new baseline contains a stream-json shape the decoder doesn't handle. Extend `crates/forge-sdk/src/transport/codec.rs` to handle it, then re-run. Iterate until clean.

A CLI bump is the likeliest way to hit the three fallback categories, which report the shape the decoder quietly absorbed rather than a parse failure:

- `unmodelled_system_subtypes` - a `system` subtype landing in the generic bucket. Model it in `TypedSystemRepr`, or add it to `EXPECTED_GENERIC_SYSTEM_SUBTYPES` if generic is right.
- `unmodelled_content_block_types` - a content block decoding to `ContentBlock::Unknown`. Model it in `ContentBlock`.
- `absorbed_by_catch_all` - a wire value a `#[serde(other)]` variant swallowed, printed as `path: wire -> "unknown"`. Add the variant to that enum.

If all scenarios pass: the decoder is up to date with the new CLI's wire surface. Proceed.

## Phase 6: Renderer / inspector adjustments (if Phase 1 flagged adds)

If Phase 1 surfaced new tool names the family table has no row for, file a tracking issue per cluster - unless `REPLACED_CLI_TOOLS` (`crates/forge-workspace/src/spawn.rs`) names it, which means forge blocks it on purpose and there is no row to catch up. The PR for those changes can land separately from the version bump PR if it's substantial, but the upgrade is incomplete until the row catches up. Pin the issue in the upgrade PR's description so future readers see the linkage.

## Phase 7: Land the upgrade

One PR with:

- `PINNED_CLI_VERSION` bumped in `crates/forge-test-harness/src/sdk_wire.rs`.
- New baselines under `crates/forge-test-harness/baselines/sdk/<NEW_VERSION>/`.
- Decoder patches (if any) in `crates/forge-sdk/`.
- Old baselines (`baselines/sdk/<OLD_VERSION>/`) deleted - they're frozen by `PINNED_CLI_VERSION` and the replay test only reads the pinned dir; keeping stale dirs is rot.

PR body should call out:
- The version delta (old → new).
- Any wire shape changes the diff surfaced.
- Any decoder extensions made to handle them.
- Links to any renderer follow-up issues (Phase 6).

## Failure modes

**Tool surface diff is empty across all probed models** - the CLI is exposing the same tools at init. Either nothing changed, or models all happen to expose the same set (rare but possible). Sanity-check by inspecting one full init event dump (`cat /tmp/forge-cli-upgrade-check/init-claude-opus-4-7.jsonl | head -1 | python3 -m json.tool`).

**Capture mode produces empty `.jsonl` files** - the harness's capture-env didn't trigger. Confirm `FORGE_WIRE_CAPTURE=1` is exported, and that the scenarios are actually `#[ignore]`-gated (only `--run-ignored only` runs them). Check `crates/forge-test-harness/tests/sdk_scenarios_*.rs` for the gate.

**Replay test passes against OLD baselines but FAILs against NEW** - most common failure. The new CLI emits a shape the decoder doesn't recognize. Look at the failing scenario's NEW baseline, find the unfamiliar `type/subtype`, extend the decoder.

**Baseline diff shows many scenarios with "removed types"** - Anthropic dropped a wire shape. Search forge source for code paths that depend on it; some may need to be removed or rewritten. Don't just delete the baseline coverage - the decoder still needs to handle the old shape gracefully if any long-lived process on the old CLI might still emit it (e.g. a running forge subprocess that hasn't restarted yet).

## Quick start (one-liner orientation)

```
claude --version                         # what's installed now
grep PINNED_CLI_VERSION crates/forge-test-harness/src/sdk_wire.rs   # what's pinned
ls crates/forge-test-harness/baselines/sdk/                          # what baselines exist
```

If installed > pinned: run the workflow above. If equal: nothing to do.

## Reference materials

- Pinned version constant: `crates/forge-test-harness/src/sdk_wire.rs` (search for `PINNED_CLI_VERSION`).
- Baselines: `crates/forge-test-harness/baselines/sdk/<version>/*.jsonl`.
- Replay test: `crates/forge-test-harness/tests/sdk_replay.rs`.
- Capture scenarios: `crates/forge-test-harness/tests/sdk_scenarios_*.rs`.
- Tool-name gate: `crates/forge-server/src/family.rs` (search for the matches against tool names).
- Decoder: `crates/forge-sdk/src/transport/codec.rs`.

## Wire-conformance cheatsheet (outside an upgrade)

Replay mode runs on every `cargo nextest run`: offline, no API cost. The
harness lives in `crates/forge-test-harness/`.

Live-capture a single scenario (or just `just conformance-capture-sdk
<test>`):

```bash
FORGE_WIRE_CAPTURE=1 cargo nextest run -p forge-test-harness \
    --no-capture --run-ignored only --no-tests=fail -P capture <test>
```

`<test>` is the test name (`wire_capture_trivial_prompt`), not the
binary id. nextest matches the test name alone, so an `sdk_`-prefixed
filter selects nothing at all. Keep `--no-tests=fail` so a typo cannot
report a clean capture.

Adding a scenario (Hard Rule #9 requires one for any new wire surface):
write `tests/sdk_scenarios_<name>.rs`, run it with the env var above,
copy the capture into
`baselines/sdk/<PINNED_CLI_VERSION>/`, and commit the test plus its
baseline together. The `real_session_*` multimodal fixtures are NOT
capture-produced - see "Real-session fixtures" above for their
regeneration recipe.
