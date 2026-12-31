# forge - project guide

A Rust workspace around Anthropic's `claude` CLI: a server that runs
multi-session orchestration, and the clients that draw it. Twenty-two crates,
layered acyclically:

```
forge-primitives ───── leaf (data shapes + the ask seam)
forge-capture    ───── leaf (microphone capture; depends on no forge-* crate)
forge-skills     ───── leaf (the shipped assets and skill runtime; depends on no forge-* crate)
forge-dictate    ───→ capture + primitives (dictation)
forge-tts        ───── leaf (speech synthesis; depends on no forge-* crate)
forge-system-one ───→ tools (decision-model client + its host-native tool family)
forge-terminal   ───→ primitives + tools (the PTY and screen model + its host-native tool family)
forge-supervise  ───── leaf (subsystem supervision; depends on no forge-* crate)
forge-mcp        ───→ primitives (the external MCP client)
forge-paths      ───── leaf (machine-local path helpers; depends on no forge-* crate)
forge-env        ───→ primitives (live environment probes)
forge-userdata   ───→ primitives + sdk (on-disk Claude user data)
forge-gateway    ───→ primitives
forge-tools      ───→ primitives + skills
forge-sdk        ───→ primitives + paths
forge-agent      ───→ primitives + env + userdata + sdk + gateway
forge-store      ───→ primitives + paths + agent + env + userdata + dictate
forge-workspace  ───→ primitives + agent + env + userdata + sdk + dictate + tts + system-one + terminal + gateway + tools + supervise + skills + browser + store
forge-browser    ───→ primitives + paths + supervise + tools
forge-server     ───→ primitives + workspace + browser + supervise
forge-test-harness ─→ primitives + sdk + workspace + server
forge-dictate-bench ─→ dictate + tts + workspace (dev-only; the runtime path depends on nothing here)
```

- **`forge-primitives`** - every type that crosses a forge-* crate
  boundary. No logic, no I/O, no async, with one recorded exception: the
  ask seam's two traits (`AskSource`, `AskSink`), stateless signatures
  kept here because the host and every ask source must both name them.
- **`forge-capture`** - microphone capture: the device, the input plan,
  the downmix and resampler, and the mono frames a host reads from it.
  A leaf: no forge-* dependency, and no knowledge of a host, a take or
  a wire - so a client's shell captures through it and `forge-dictate`
  takes its sample rate.
- **`forge-dictate`** - the dictation primitive: audio in, text out.
  Owns its model files, speech recognition and normalization, and takes
  audio as mono frames a host pushes in. Its forge-* dependencies are the
  capture leaf, for the sample rate, and `forge-primitives`: the leaf
  rule's intent is that a leaf grows no workspace or server coupling, not
  that it takes no primitives, and the types its host trait crosses on are
  primitives. It knows nothing about the program embedding it, so it must
  not grow one: the only session surface it may name is
  `forge_primitives::SessionSlot` and the `DictateHost` trait it defines,
  and a doc comment about a keypress, a composer or a workspace session
  type is a bug.
- **`forge-tts`** - the speech primitive: text in, audio chunks out. Owns
  the Kokoro-82M engine (ONNX Runtime in process, with Misaki and its
  bundled espeak-ng for G2P), the model files a speaking model is made of,
  sentence splitting and the utterance bound. A leaf: no forge-* dependency,
  and no knowledge of a seat, a tool or a wire, so a host pushes text in and
  reads chunks off a channel.
- **`forge-system-one`** - the System One decision-model client: the
  `[systemone]` config shape, the wire question/answer types with their
  validation, and the HTTP call with its timeout and error mapping. A
  leaf, but for `forge-tools`: its `tools` module is
  the systemone host-native tool family, and its own types stay there even
  once another crate reads them.
- **`forge-terminal`** - one terminal per seat: the PTY, the screen model
  and the read loop, the OSC 133 scanner and the shell integration scripts,
  the text extractor, the attach repaint, and the state classifier.
  `alacritty_terminal` is its only terminal dependency; the event loop is
  forge's own, because the client's stream is the raw bytes and that loop
  consumes them. A leaf, but for `forge-primitives` and `forge-tools`: its
  `tools` module is the terminal host-native tool family, and beyond the
  caller's slot it carries no knowledge of a socket or a session - the
  workspace keys it by the slot, the server carries its bytes, and the
  client draws them.
- **`forge-supervise`** - supervision for forge's long-lived background
  tasks: one registry that starts a member's future, restarts a death with
  bounded backoff, refuses to resurrect a deliberate stop, and answers a
  snapshot of what is running. A leaf: no forge-* dependency, and a
  member's own loop stays in the crate that owns it.
- **`forge-skills`** - the shipped assets and the skill runtime machinery:
  the 105 skills (including the handoff, wizard and review-loop skills),
  the 34 agent definitions, the wizard's template and the orchestrator
  charter, with the `ShippedSkill`/`ShippedAgent` tables that name them,
  plus the `runtime` module's skill catalogue, prompt derivation,
  materialisation, listing renderer, command rows and overrides that the
  claude-headless port consumes (the port pins this crate); its
  materialisation reads `CLAUDE_CODE_TMPDIR`/the temp dir and the clock,
  and its repository check runs `git`. It depends on serde_json only and
  stays a leaf with no forge-* dependency, no installation, no path policy
  and no persistent state, so a crate that only needs to name an asset can
  depend on it without dragging the workspace in. `forge-workspace` carries
  the agent installer and the skill sweep and re-exports the tables.
- **`forge-gateway`** - the account pool: one backend per `forge.toml`
  provider token (credential resolution, the usage probe's HTTP +
  payload mapping), plus account selection by declared
  models, account health, probe scheduling and backoff.
  Depends on forge-primitives only; the `claude-code/<version>` user agent
  and the TLS-trust client arrive through the `ProviderHost` port
  forge-agent implements, so the crate stays HTTP + mapping and never
  spawns the CLI.
- **`forge-mcp`** - forge's external MCP client: the server config load,
  normalization, policy, status rows and `McpHost` lifecycle (`config`);
  the stdio and remote transports - SSE and streamable HTTP - with their
  schema and stream layers, and the WebSocket client its ws transport uses
  (`transport`, `websocket`); the `Client` enum over stdio, remote
  and WebSocket, input-required replay, the call watchdog and cancel, and
  pagination (`client`, `list`, `call`); the `mcp_call` and
  `control_read_resource` control path, the tool catalogue surface,
  `ToolDisplay`, the `headersHelper` runner and the staged `mcp_call`
  envelope (`control`, `control/staged`); URL elicitation over the
  `-32042` JSON-RPC error with its context and roots (`elicitation`); the
  resource handlers and the five MCP glue tool schemas
  (`ListMcpResourcesTool`, `ReadMcpResourceTool`,
  `ReadMcpResourceDirTool`, `RefreshMcpTools`, `WaitForMcpServers`) in
  `resources`; the MCP skills extension (`skills`); the ToolSearch
  schema, matcher and empty-result guidance (`deferred`); the wire names,
  server capability checks and tools-changed supervisor (`tools`);
  status-error redaction (`redact`), the image pipeline (`image`) and the
  pure helpers (`support`). Its `host` module is the seam it runs behind
  (`SettingsHost`, `ChildEnvHost`, `HttpHost`, `ControlBridgeHost`,
  `HookHost`, `SessionHost`, `SkillsHost` and `StderrHost`, the host's
  stderr sink, carrying the reference's raw stderr sentences and the
  crate's own diagnostics (the settings-load failure, the dropped
  over-deep JSON payload report and the JSON parser-unavailable
  report), composed as
  `Host`, with `McpHost::new(host)`, `McpHost::connect(host, specs,
  user_agent)` and `McpHost::launch(host, ...)`), so the crate carries no
  host of its own. External servers only: the crate carries no in-process
  SDK-server transport and no JavaScript-formatting JSON layer. It depends
  on `forge-primitives` and no other forge crate, and no workspace crate
  depends on it yet. The `claude-headless` port has not switched to it:
  its own `src/mcp.rs` still carries its client until the port adopts it,
  replacing its `src/mcp.rs` with a facade over `forge-mcp`.
- **`forge-paths`** - the machine-local path helpers: forge's app-support
  base (the logs, the single-instance lock and the state store sit under
  it), the config-dir digests the lock and the store key on, and the
  `projects/` join for a caller that already holds a resolved
  `config_dir`. A leaf: no forge-* dependency, and per hard rule 14
  nothing here reads the launch directory. A crate that needs only a
  path depends on this rather than on `forge-sdk`; the sdk re-exports the
  three infallible joins and keeps an `app_support_dir` wrapper answering
  its own error type, for callers that already depend on it.
- **`forge-env`** - live environment probes: the git diff scanner and
  state reader, the config watch, the file index,
  the process tree, timezone, token usage and pricing, worktrees, and the
  TLS trust a probe inherits. Distinct from `forge-paths`, which joins
  what a config dir already names while this crate runs the commands and
  walks the machine that answer what the environment is; distinct from
  `forge-userdata`, which owns the Claude records forge reads and mutates,
  while this crate measures and computes over machine state (its
  `token_usage` rolls up the same transcript tree from the measuring side).
  Depends on primitives.
- **`forge-userdata`** - on-disk Claude user data: the sessions catalog
  and its mutations, settings documents, memory files, and the transcript
  replay synthesizer. Depends on primitives and sdk (its error type and
  the `projects/` join). The two crates were split out of
  `forge-agent` so a caller that needs only environment reads or only
  on-disk user data stops dragging the agent in; `forge-agent` keeps
  cloud, translate and tooling.
- **`forge-tools`** - one module per integration: the Gotify and Slack
  connectors, the cron scheduler's family, the outbound Vaultwarden
  client, and the vault family's own session, fourteen tools: thirteen
  single tools plus `vault__batch`, and parked calls (every vault operation
  requires one approval, except that a batch `get` whose reveal destination
  moved under its card takes one additional confirmation card and a partly
  cached single `vault__get` whose cached fields lose their approval while
  its card waits re-parks a fresh full-field card and takes that approval; a
  declined or sent-back call is refused rather than approved. An identical
  repeat read by the same seat while the vault session is unlocked reuses
  that approval with no card and no ask frame, audited `cached`, and an
  all-cached read-only batch runs with no card; writes are never cached;
  every valid write call parks a card). Depends on
  forge-primitives and forge-skills. Two of the small host-native tool
  families live here with their facades - settings and documents - each a
  `HostToolProvider` over a facade trait its host implements; the workspace
  keeps only the host side (the code that reads forge's own config, store
  and state) in its `mcp_host` module, so the tool text and the family's
  tests sit beside the family rather than in the core. The other families
  live with the crate that owns them - `forge-browser`, `forge-terminal` and
  `forge-system-one` each carry theirs (terminal is a leaf but for
  `forge-primitives` and `forge-tools`, systemone is a leaf but for
  `forge-tools` only, and the browser crate is not a leaf);
  review and voice stay in the workspace until their own crates land.
  Gotify's subscription set, app index
  and message dispatch into sessions arrive through the `GotifyHost`
  port forge-workspace implements. The Slack family lives here too: its
  clients, the subscription set each pump sweeps, the durable cursors and
  followed threads, the held drafts and the pumps behind `SlackStore` (the
  durable records), `SlackEmit` (the wire frames, the subscription
  announcement and the delivery into a session) and the shared `AskSink`;
  its host-native facade and fifteen tools behind `SlackFacadeHost` (the caller's
  `[[slack]]` binding, project and subscription identity), registered as
  one `HostToolProvider`. forge-workspace implements all four seams. The cron
  family - the schedule set, its mutation policy, the due-fire pass and the
  `cron__*` tools - lives here behind `CronStore` (its durable rows, the
  fired-prompt pairing included, live in `forge-store`; the seam and policy
  stay here), `CronEmit` (the schedule announcement and the service
  notices), `CronHost` (delivery into a session and the shutdown flag) and
  `CronFacadeHost` (the caller's project and thread label); the workspace
  keeps the project catalogue, the session pool, the Command bus, the store
  and the supervisor's tick. The vault family owns its tool
  descriptions, its ask registry and the policy behind answering one: the
  workspace keeps the machine-wide `[vault]` session and the registry
  handle, implements `VaultHost` (the live session, the caller's cwd) and
  `VaultEmit` (the wire frames its updates map onto), and registers the
  family's `HostToolProvider` and `AskSource`. The `native` module holds
  two seams: `native::host` is the host-native tool seam (`HostTool`,
  `HostToolProvider`, `HostToolSpec`) every forge tool family implements,
  and the remaining modules are the native-tool seam for the tools the
  engine runs in-process: a moved family owns its description, validation,
  execution and result formatting behind a host port the claude-headless
  port implements, while the port keeps the tool order and advertisement,
  the schema coercions, the permission gate and its ask frames, the hooks,
  the tool context and the engine dispatch. The
  moved families are `native::file` (Read, Write, Edit, NotebookEdit,
  Glob and Grep, with their structured-patch line diff and search
  helpers, behind `FileHost` and `FileState`), `native::lsp` (the LSP
  tool, behind `LspHost`),
  `native::web` (WebFetch and WebSearch, with their HTML-to-markdown and
  fence helpers, behind `WebHost`), `native::monitor` (the Monitor tool,
  its ws target guard and notification texts, behind `MonitorHost`),
  `native::task_stop` (TaskStop and its id display, behind `TaskStopHost`),
  `native::skill` (the Skill tool, its fork decision and prompt helpers,
  behind `SkillHost`) and `native::worktree` (EnterWorktree and
  ExitWorktree behind `WorktreeHost`, with the moved git worktree engine
  the claude-headless port's launch and agent-isolation paths call
  directly). `native::report_findings` carries the ReportFindings body and
  its schema validation, `native::repair` the streamed tool-input repair
  behind `RepairHost`, `native::result_persist` the result persistence
  behind `ResultPersistHost`, `native::messaging` `SendMessage` and
  `ListAgents` behind `MessagingHost`, and `native::registry` the built-in
  tool definitions data, the built-in name tables and the `--tools`
  grammar; these are exposed for the claude-headless port, which has not
  adopted them yet.
  `native::bash` carries the Bash gate's command-analysis seam and the
  Bash tool body: the parser, the AST classifier and the removal guard are
  host-free and called directly by the claude-headless port's Bash gate,
  with only the path-gate answers arriving through `BashPermissionsHost`,
  and the tool body itself - shell selection and snapshots, the foreground
  spawn and capture, output shaping and persistence, the git-operation
  detection and the entrypoints - runs behind `BashHost`. `native::bash`'s
  `edit_diff` module carries the port's `bashEditDiff` engine: the
  enablement gates and the shadow-repository snapshot and diff shape behind
  `BashEditDiffHost`, with the read-only command analysis's
  `reference_read_only_command` and its wrapper and timeout helpers
  exposed for the claude-headless port's Bash permission analyzer; the
  settings read, canonicalised temp root and child git resolution stay in
  the claude-headless port. The port's sandbox, shell-task registry, and
  the Bash child's process spawn and child environment stay in the
  claude-headless port. The moved families are a separate seam from the
  host-native tool families and are not declared through `native::host`.
  No generic host-port trait: the variety is still small, and a trait
  waits until it is real.
- **`forge-sdk`** - owns the agent subprocess (the certified
  `claude-headless` port, or the `claude` CLI when the `cli` engine is
  named): stream-json codec, transport, control dispatch, the host-native
  tool transport (`host_tools::HostToolProvider` and `Options::host_tools`:
  the catalogue is declared in the initialize control request's `hostTools`
  field and answered over `host_tool_call`), Options. The SDK carries no
  MCP server of its own; external MCP servers ride `--mcp-config`.
- **`forge-agent`** - drives one SDK Client behind a channel-based
  `Agent`/`AgentHandle`. Owns cloud, translate and tooling; the
  environment and on-disk user-data halves live in `forge-env` and
  `forge-userdata`. Its auto-approve predicate matches the declared
  host-tool names exactly, and its prompts speak of forge's native host
  tools.
- **`forge-store`** - the durable redb store: one database per config dir
  at `<app-support>/stores/<hash-of-config-dir>.redb`, with one module per
  table-owning feature (including sessions, tasks, reviews, handoffs, cron and
  cron-name pairing, Slack, Gotify, biometric enrolments, account-usage
  cache, token usage, pricing, policy notes, board-seen stamps, session-tag
  scans, task history, chases and archive, and the installed dictation and
  speaking models) and the store migrations (retired-table drops, the
  seat-label rewrite to `orchestrator`, the engine-spelling boot pass, the
  one-time seat-state seed to `idle`, and the `in_turn`-to-`working`
  seat-state rewrite).
  Depends on primitives, paths, agent, env,
  userdata and dictate (table rows carry the upstream types);
  `forge-workspace` re-exports the crate as `store`.
- **`forge-workspace`** - multi-session orchestrator. Owns
  `DomainSession` + per-session `SessionTask` actors, the per-session
  host-native tool catalogue (`build_forge_catalogue`: 102 tools for a
  thread, 109 for an orchestrator, declared alphabetically; the
  orchestrator-only verbs are the four `agents__*` - `spawn`, `despawn`,
  `update` and `capacity` - and three `tasks__*` - `approve`, `raise` and
  `policy`), declared to the engine in the initialize control request's
  `hostTools` field and answered over `host_tool_call`, and the peer
  envelope parser a view reads delivery prose through. Single core-facing
  facade.
- **`forge-server`** - the server: what a client reads of the core, and
  no view of its own. The read surface a client uses, the session records
  as a view sees them, the transcript
  fold that says where a conversation's turns sit and the task endings it
  carries, the sub-agent instance list the session task's own fold keeps and
  pushes, the call-output read the socket answers from its held conversation
  (with the workspace's tail reader re-exported for views), the boot path the
  `forge` binary runs, and the socket that carries all of it to whatever is
  drawing.
  Sits between `forge-workspace` and the clients, so another client
  attaches beside the one that exists rather than duplicating it.
  Nothing here may depend on a view. It reaches the workspace for the one
  thing a session record cannot answer alone - whether a tool's input
  parses into a lifecycle block - and does that through `forge-workspace`
  rather than `forge-agent`, so the agent layer stays behind the
  workspace facade. This crate ships the `forge` binary; an external MCP
  server a session configures is unrelated to it.
- **`forge-browser`** - the server's browser: one CEF host process per
  org profile (the org's `browser_profile`, else the project's override,
  resolved from `forge.toml`), shipped as its own signed `Forge Browser.app`
  beside the server's state so the server never links CEF; the host owns
  the profile's tabs, and the service keeps each session's current tab; the
  vendored Playwright driver that speaks MCP to the server and CDP to that
  host's DevTools endpoint, one per session that holds a tab and scoped to
  that tab's page;
  WebP frames per tab over the profile's own local socket,
  multiplexed by tab; the org profile store
  under `profiles/<org>/<name>` and its one-time legacy-tree deletion; the
  idle release; and the service the browser tools and every viewer call.
  `forge-workspace` carries the `BrowserHost` port and the host side of the
  family's facade; the frame's wire shape is a `forge-primitives` type, and
  a viewer's drawing is the client's.
  Its `tools` module is the browser host-native tool family - the
  Playwright tool surface, the 32-spec table and the facade trait the
  workspace implements over the fleet - so the tools register from the
  crate that drives the browser they speak to.
- **`forge-test-harness`** - wire-conformance harness for the session
  socket's recorded contract and the opt-in engine parity matrix.
  Dev tooling, not a published crate.
- **`forge-dictate-bench`** - the dev-only model-exploration tooling the
  monthly `model-portfolio-review` skill runs: live-role resolution off a
  copy of the live store, the STT exploration sweep (the feed's candidates,
  the download budget, the load smoke and the three comparison questions),
  the speaking-loop bench (the Kokoro ONNX variants the engine loads,
  scored over the bundled public corpus), and the fixture-corpus bench that
  writes the committed trend file. Dev-only: nothing in the runtime path
  depends on it, `just bench`, the `dictate-sweep*` and `voice-sweep*`
  recipes run it, it reads the workspace's testing-gated config read, and
  it calls the role resolver the workspace's runtime API exposes. Its own
  tested-state and results files live under the bench cache; it owns no
  forge store.

**The client** lives in `client/` - a Svelte page (`client/src/`) inside
a thin Tauri shell (`client/src-tauri/`) - and is its own workspace root,
drawn entirely off the socket. **The page holds the socket on every
client** (`client/src/socket.ts`): desktop, Android and the web all dial
the same transport, and the Tauri shell owns no connection of its own. The
shared core is TypeScript; the only client-specific capabilities cross a
no-defaults `Platform` seam (`client/src/platform/index.ts`:
`client/src/platform/web.ts` for a browser, `client/src/platform/tauri.ts`
for the Tauri shell). **The seam's 32 members - including `shellBrowserChords()`
and a `setBrowserKeyboard()` returning a Promise - are all required and both
clients implement each explicitly; there is no base implementation and no
default method**, and a source sweep (`client/src/platform-boundary.test.ts`)
forbids `@tauri-apps`, `__TAURI_INTERNALS__`, `isTauri` and `canHost(` in
non-test `.ts` and `.svelte` sources under `client/src/` outside
`client/src/platform/` (test files are skipped). The thin Tauri shell carries
the OS capabilities - the native picker and save dialog, notifications, share
intake, microphone capture, clipboard, biometrics, updates and the perf sink -
and, on macOS, the local key monitor for the browser takeover's chords; most
`Platform` members are implemented over its OS-native commands and events,
while `hasNativeUpdater`, `needsPdfJs` and `dictationDeviceKey`
are plain TypeScript answers. It holds none of the socket, the records or the
browser viewer and canvas.

**Single-instance per config dir.** One `forge` owns a config dir
(`$CLAUDE_CONFIG_DIR`, else `~/.claude`) and manages many sessions in
it; a second is refused at boot with the holder's PID. The `flock` lives
on a machine-local lockfile under forge's app-support dir, not the
config dir, because `flock` binds the inode and the config dir's files
are rewritten by rename. A file-sync daemon applying an incoming change
the same way would swap the lock inode out from under a running forge
and let a second instance start. `single_instance.rs` has the full
reasoning.

**Config vs state.** `forge.toml` (under `<config_dir>/forge/`) is the
only file forge reads for config: hand-authored, safe to sync, and
written by forge only through the settings host tools' held write - a
validated temp file renamed over the path. A running forge watches this one file
and re-reads it on a change, applying what can take effect without a
restart and naming the keys that need one. All runtime state (durable crons, Gotify subs, Slack
subs and sweep watermarks, dynamic threads, session ids, usage cache)
lives in one machine-local redb DB per config dir, under `<app-support>/stores/`
beside the per-config-dir lock, so a second config dir owns its own state.
None of it belongs in a synced config dir: the DB churns roughly once a
minute, redb's binary file cannot be merged, and the lock's inode must stay
put.

**No model assumptions in code.** The binary is generic over whatever
model the `claude` CLI can drive: every model-shaped value the machinery
needs - context and auto-compact windows, token budgets, slugs, any
per-model parameter - is a `forge.toml` key in a per-model table, so
changing the model is a config edit and never a code change. A value the
config does not set is passed through as nothing, not as a default
guess; a new key owes the book's `configuration.md` in the same PR.

## Crate placement guide (where does my new code go?)

Work top-down; first match wins, except that item 19 (the durable store)
decides a durable redb table, its store row type and store migrations
ahead of the domain items below.

1. **Audio, speech recognition, or turning either into text?** (model
   fetch, transcription, transcript normalization)
   -> `forge-dictate`. It leans on the capture leaf below and on
   `forge-primitives` for the seat its host trait crosses on, and on
   nothing else of the workspace, and its own types stay there even once
   another crate reads them. Wanting a forge-* dependency here beyond the
   capture leaf and primitives is a design problem, not a dependency
   problem. **Text into speech?**
   (the engine, its model files, the sentence split, the utterance bound)
   -> `forge-tts`, a leaf beside it. The two directions are separate leaves
   on purpose - disjoint model families and dependencies - and a leaf
   holding both would be one crate with two unrelated engines.
2. **Opening a microphone?** (the device, its config negotiation, the
   downmix and resampler, the frames a host reads)
   -> `forge-capture`. A leaf: it may not depend on any forge-* crate and
   knows nothing about a host, so a host that captures - a client's own
   shell - builds on it.
3. **System One decision-model I/O, or its host-native tool family?**
   (the `[systemone]` config shape, the wire question and answer types
   with their validation, the HTTP call, the `systemone__*` tools and
   their facade) -> `forge-system-one`. A leaf but for `forge-tools`,
   whose host-native tool seam its `tools` module crosses on; its own
   types stay there even once another crate reads them.
4. **A terminal's PTY, screen model, command marks or repaint, or its
   host-native tool family?** (the read loop, the OSC 133 scanner and the
   shell scripts, the text extractor, the state classifier, the
   `terminal__*` tools and their facade) -> `forge-terminal`. A leaf but
   for `forge-primitives` and `forge-tools`, whose host-native tool seam
   its `tools` module crosses on; beyond the caller's slot the tools
   carry, it knows nothing about a socket or a session - the workspace
   keys it by the slot, the server carries its bytes, the client draws
   them.
5. **A type that crosses a crate boundary?** (envelope, snapshot
   struct, hook payload, anything sent over a channel or touched by
   more than one crate) -> `forge-primitives`. Data shapes only. A store
   table's own row type is the exception: it lives beside its table module
   in `forge-store` (item 19). The ask
   seam's two traits (`AskSource`, `AskSink`) are the recorded exception:
   signatures with no state, no I/O and no async, kept there because the
   host and every ask source must both name them.
6. **Provider credential, probe or usage mapping?**
   (how one `forge.toml` provider token authenticates, what endpoint
   its usage probe hits, how the payload maps to a snapshot, how a
   probe failure is classified), or is it which account a session
   spawns under, whether an account is healthy, or when it is next
   probed? -> `forge-gateway`, one backend per token and the account
   pool. What a failure's disposition is (retry or re-mint) stays in
   the workspace's account loader.
7. **I/O for an integration, inbound or outbound?** (its stream client,
   REST lookups, subscription matching, reconnecting subsystem pump, a
   provider's client and crypto), **or the cron scheduler's policy and fire
   pass** -> `forge-tools`, one module per integration (its durable
   schedules live in `forge-store`).
   The family owns its own state, its host-native tools and its held asks -
   Gotify is the exception: its tools and in-memory subscription state still
   live in the workspace (the durable subscription rows live in
   `forge-store`), while what it needs from the workspace arrives through a
   host port (Gotify's `GotifyHost`, the Slack family's `SlackStore`,
   `SlackEmit` and
   `SlackFacadeHost`, the cron family's `CronStore`, `CronEmit`,
   `CronHost` and `CronFacadeHost`, the vault family's `VaultHost` and
   `VaultEmit`). A family's tools implement `forge-tools`'s host-native
   tool seam (`native::host::HostTool` / `HostToolProvider`), never built against
   forge-sdk.
   A native tool moved out of the claude-headless port (LSP, WebFetch,
   WebSearch, Monitor, TaskStop, Skill, EnterWorktree, ExitWorktree and
   the file tools: Read, Write, Edit, NotebookEdit, Glob and Grep today)
   goes in `forge-tools`'s `native` module behind a host port the
   claude-headless port implements, separate from the host-native tool seam
   the forge families declare through. The small tools and registry also
   live in `native`: `report_findings` (the ReportFindings body), `repair`
   (the streamed tool-input repair behind `RepairHost`), `result_persist`
   (the result persistence behind `ResultPersistHost`), `messaging`
   (SendMessage and ListAgents behind `MessagingHost`) and `registry` (the
   built-in tool definitions data, the name tables and the `--tools`
   grammar), exposed for the claude-headless port and not yet adopted by
   it. The Bash gate's command-analysis modules (the parser, the AST
   classifier, the removal guard and the permission analyzer today) and
   the Bash tool body also live in `native`: the parser, AST classifier
   and removal guard are host-free and called directly by the
   claude-headless port, the path-gate answers arrive through
   `BashPermissionsHost`, and the tool body runs behind `BashHost`. The
   bash edit-diff engine (`bashEditDiff`) also lives in `native::bash`:
   the enablement gates and the shadow-repository snapshot sit behind
   `BashEditDiffHost`, with its `reference_read_only_command` helpers
   exposed for the claude-headless port's analyzer and the settings read,
   temp root and child git resolution staying in the claude-headless port.
   The port's permission gate, sandbox, shell-task registry, the Bash
   child's process spawn and child environment, and hooks stay in the
   claude-headless port.
   Two of the small families belong here on the same terms - settings and
   documents: the tool text, the facade trait and its mock live in
   `forge-tools`, and the workspace keeps only the host impl in its
   `mcp_host` module. The others live with their owner: browser, terminal
   and systemone in their own crates' `tools` module, review and voice in
   the workspace until their crates land.
   **External MCP client I/O** - the transports, config load, status and
   policies, pagination, `tools/call`, staged control calls, URL
   elicitation over the `-32042` JSON-RPC error, resources, the MCP skills
   extension, the MCP image pipeline and redaction, the ToolSearch schema,
   matcher and empty-result guidance and the five MCP glue tools - lives
   in `forge-mcp`, behind the `host` seam a caller will implement, which
   carries the settings, child environment, HTTP trust, control bridge,
   hooks, session and skills answers the client cannot work out itself, plus
   the host's stderr sink, carrying the reference's raw stderr sentences
   and the crate's own diagnostics (the settings-load failure, the dropped
   over-deep JSON payload report and the JSON parser-unavailable
   report). It
   depends on `forge-primitives` and no other forge crate, and no workspace
   crate depends on it yet; the `claude-headless` port has not switched to
   it, and its own `src/mcp.rs` still carries its client until the port
   adopts it, replacing its `src/mcp.rs` with a facade over `forge-mcp`.
   forge's own families are host-native tools rather than an MCP server and
   do not depend on it.
8. **Speaks stream-json to the agent subprocess?** (decoder,
   control_request subtype, transport, host-native tool transport,
   OptionsBuilder) -> `forge-sdk`. The CLI wire is tested by forge-sdk's
   decode tests and the private port repository's differential probes.
9. **Live state about the user's environment?** (git watcher, env
   probes, settings IO)
   -> `forge-env` for machine-local reads (`git_diff`, `worktree`,
   `processes`, `file_index`, `token_usage`, the TLS trust a probe
   inherits) and `forge-userdata` for `~/.claude*` files (`catalog`,
   `settings`, `memory`, `transcripts`). Async, may shell out.
   **OAuth and Anthropic API talk** stay in `forge-agent::cloud`.
10. **The browser the sessions drive?** (a host process, the driver, a tab, a
    frame, an org profile, the idle clock) -> `forge-browser`, which the
    server owns as a fleet and the workspace reaches through the `BrowserHost`
    port. A frame's wire shape is a `forge-primitives` type; a viewer's
    drawing is the client's.
11. **Orchestration across projects, sessions, accounts, `forge.toml`,
    or the command bus?** -> `forge-workspace`. Adds `Workspace` methods,
    `Command` variants, `SessionUpdate` events. A read a VIEW needs is a
    verb on the view surface below, not a bare method.
12. **A session record as a view sees it, or a decision any view would
    make over one?** (the render-ready record, the reducer that derives
    it, the transcript fold that says where a conversation's turns sit)
    -> `forge-server`. Sits
    between workspace and the views; the test is "does this render?" -
    if it does, it is the view's.
13. **A widget, screen, layout, or per-view presentation state?** -> the
    client: draw it in `client/src/`. The page holds the single socket on
    every client (`client/src/socket.ts`), so anything that reads or writes
    the core stays in the page; anything that needs the OS crosses the
    no-defaults `Platform` seam (`client/src/platform/`) to the thin Tauri
    host's commands and events. A further Rust view is a crate of its own,
    built against the socket in `forge-server` rather than against the
    core: it reads through the view surface in `forge-server` and never
    `forge-workspace`, and starts no subsystem of its own.
14. **The session socket's recorded contract or the engine parity matrix?**
    -> `forge-test-harness`.
15. **Supervision of a long-lived background task?** (its restart policy,
    its stop, the snapshot of what is running) -> `forge-supervise`. A
    leaf: it may not depend on any forge-* crate, and a member's own loop
    stays in the crate that owns it.
16. **A shipped asset, the table that names one, or the skill runtime
    machinery?** (a skill, an agent definition, the wizard's template, the
    review loop, the orchestrator charter, or the catalogue, prompt
    derivation, materialisation, listing, command rows and overrides the
    claude-headless port consumes) -> `forge-skills`. A leaf with serde_json
    as its only dependency: it may not depend on any forge-* crate, and the
    agent installer, the install paths, the byte comparison and the skill
    sweep stay in `forge-workspace`.
17. **A machine-local path helper?** (forge's app-support base, a
    config-dir digest, the CLI's `projects/` join) -> `forge-paths`. A
    leaf: it may not depend on any forge-* crate, and nothing there may
    read the launch directory (hard rule 14). A crate that needs no
    other sdk surface depends on this rather than on `forge-sdk`.
18. **Dev-only model-exploration tooling?** (the STT exploration sweep, the
    speaking-loop bench, the fixture-corpus drift bench, and the live-role
    resolution they share) -> `forge-dictate-bench`, a dev-only crate the
    monthly `model-portfolio-review` skill runs. Nothing in the runtime path
    may depend on it; it reads the workspace's testing-gated config read,
    and the role resolver it shares with the boot is public API.
19. **A durable redb table, its row shape, or a store migration?**
    -> `forge-store`. One database per config dir; a table-owning
    feature's module (`sessions.rs`, `state.rs`, `slack.rs`) sits in
    `crates/forge-store/src/` beside `lib.rs` and may own several tables.
    A type the store defines for its tables lives beside its module even
    when other crates import it (`SessionRecord`); a type already owned
    by `forge-primitives` (tasks, cron, Slack, review, handoff, usage) or
    another upstream crate stays where it lives (`forge-env`,
    `forge-userdata`, `forge-dictate`, `forge-agent`). `forge-workspace`
    re-exports the crate as `store`.

**The view surface is built, reads and writes.** A view reads the core
through named verbs by subject - `roster`, `session`, `agents`,
`accounts`, `reviews`, `threads`, `connectors`,
`dictate`,
`dictate_models`, `voices`, `conversation`, `slash_commands`,
`subagents`, `subagent_cards`,
`file_index`, `resumable_sessions`,
`header`, `mcp_servers`,
`processes`, `work`, `board`, `background_tasks`, `monitors`, `pending_asks`,
`service_status`
and `usage` - receives changes through
`subscribe_client()`, and acts through `dispatch()`, which is a verb rather
than an accessor so a view is handed the commands it needs and not the whole
core. All of them exist in `forge-server`, and the client reads its
project roster and agent rows, the
task board's fleet and per-project rows through `board`, the
account pool, the thread registry, connector subscriptions and dictation
state, and its
composer's data through `slash_commands`, `subagents`,
`file_index` and `resumable_sessions`, and the conversation,
header, inspector and the asks it answers through
`conversation`, `header`, `mcp_servers`, `processes`, `monitors` and
`pending_asks`, and dispatches its composer's send, its prompt answers and
its take's controls. `subagents` is the
CLI's catalogue of the agent types that exist, not a record of the ones
that ran: an instance's cards and the calls under them are folded from
the conversation it appears in. Two refreshes ask the core for a new
snapshot - `refresh_context_usage`, asked on a seat's read, on a turn
finishing on a seat a page shows, and on a compaction settling, and
`refresh_mcp_snapshot`, asked on the seat's read when it reports no
snapshot. A read a further view
would want goes on that surface; a read only one view makes stays a plain
method.

Legitimate splits are common (a git-diff feature touches env +
workspace + server). Rule of thumb: logic/IO/subprocess a probe needs ->
`forge-env`, on-disk Claude records -> `forge-userdata`, cloud/translate/
tooling -> `forge-agent`; cross-crate shape -> primitives; multi-session
state -> workspace; a session record as a view sees it -> forge-server;
anything a person sees -> the client. When unsure between a shallow crate
and a deeper one, bias toward the deeper crate.

### Anti-patterns (caught in review repeatedly)

- **Work in a view that belongs behind the port.** A page draws; anything
  that needs the OS goes behind the no-defaults `Platform` seam
  (`client/src/platform/`) and the thin Tauri host's native picker and save
  dialog, notifications, share intake, microphone capture, clipboard,
  biometrics, updates and perf sink, and on macOS the local key monitor for
  the browser takeover's chords. The socket is the page's own
  (`client/src/socket.ts`) on every client and is not routed through the
  host or the browser host. In Rust, a probe or scan a view asks for runs
  its `tokio::process::Command` in `forge-env` (the subprocess that IS the
  agent belongs to `forge-sdk`) and reaches the view through workspace's
  re-export - a scan awaited off the render path, its result returned over a
  channel of its own.
- **A `SessionUpdate` variant for purely view-internal data.** If the
  producer and the only consumer are the same view, use a channel
  between its own halves rather than the shared vocabulary every view
  subscribes to.
- **Cross-crate type duplication.** Same-shaped `Foo` in two crates
  means one is wrong; lift to primitives or import the re-export. The
  exceptions are the crates at the edge of the graph - `forge-capture`,
  `forge-tts`, `forge-system-one`, `forge-mcp` (the external MCP client,
  which no workspace crate depends on yet), and `forge-dictate` (which
  leans on the capture leaf and on primitives, and on nothing else of the
  workspace): their types stay in them and consumers import them from
  there.
- **Provider dispatch outside `forge-gateway`.** A match on
  `Provider` in workspace or a view is the thing this crate exists to
  delete; route through `forge_gateway::backend(token)` instead.
- **Workspace methods bypassing the Command bus for user actions.**
  User-initiated actions go through `dispatch(Command)`; query-style
  refreshes are direct inherent methods. Don't conflate them.

## The server stack and the client stack

Two stacks, and one test decides which side a thing is on: **does
removing it change what the data IS, or only how it is DRAWN?** Only
drawn means it belongs to the client.

- **The server stack** is `forge-server` and everything under it: what a
  client reads of the core, the records as a view sees them, the folds,
  the working tree as state, and the socket that carries it. It is what a
  client cannot work out for itself, and it is the same for every client.
- **The client stack** is whatever draws: the Svelte page in `client/`
  today, whatever lands beside it after. Glyphs, colours, weights,
  spacing, an order
  chosen for display, the label a row is spelled with, the stripping of a
  command's escape sequences - any choice about appearance rather than a
  fact about the session.

Three things hold at the line:

- **The client relies on the server completely, and `forge.toml` stays
  the single source of truth.** So the server MAY hold a catalogue, a
  set, an index or a setting that a client reads - that is the server
  doing its job. What it may NOT hold is the decision about how any of it
  appears.
- **The server owns no git-level presentation.** It carries the working
  tree as state - the branch, what changed, and the changed files' raw
  hunks - and nothing that renders any of it: no colouring, no tree, no
  folding, no highlighted excerpt. A hunk crosses as lines with their
  kinds and line numbers, which is what changed; how any of it appears
  is the client's.
- **A presentation the client needs moves into the client; it is never
  dropped.** A thing both need keeps its home on the server with only
  the presentation half leaving, so the server stays the full statement
  of what the data is and any view draws it from there.

## Communication contract (MVVM)

The core's contract to a view is **one entry point in each direction**:

- **view -> core:** `Workspace::dispatch(Command)`. One enum, one
  entry point, every user-driven action.
- **core -> view:** `SessionUpdate` via `Workspace::subscribe_mirror()` or
  `subscribe_answerer()`. Every caller gets a stream of its own, so a second
  view attaches beside the one that exists; a stream carries what the
  workspace emits after that call and nothing before it, so a view that
  attaches late reads what it missed from the subject's snapshot. The old
  `Workspace::subscribe()` - first caller took a pre-attach backlog - had no
  production caller and is gone. The socket's fold takes the mirror at boot;
  each client takes `subscribe_client()` through the surface with its role.

That is the whole contract: no callback hooks, and no state shared between a
view and the core. (The transport keeps its own bookkeeping behind a mutex,
which no view sees.)
A view holds no `Arc<AgentHandle>`; query-style
refreshes (`refresh_context_usage`, `refresh_mcp_snapshot`) are direct
`Workspace` methods
rather than Command variants. `DomainSession` keeps only
workspace-internal routing metadata; all operational state a view
renders lives on the session record `forge-server` derives for it.

**Both enums address a session by its slot.** A slot is the
`(org, project, label)` triple `forge-primitives`' `SessionSlot`
carries: it names the seat, and the claude session id names the
occupant. `/new` and `/resume` swap the occupant and leave the slot
alone, so every `Command` carries a slot and every `SessionUpdate`
routes on one. A session id survives only where the `claude` CLI or the
child's own address needs it: the `--session-id` / `--resume`
arguments, the gateway binding's URL segment, the stream-json
`session_id` field, and the transcript filenames (with the caches that
mirror them). `SessionUpdate::Connected` and `SessionReplaced` also
carry one, since they announce a new occupant: the id is their payload,
the slot is still their address.

**One nuance that surprises people:** `forge-workspace` is a **thin
facade, not strong isolation**. The boundary is enforced at the
dependency graph (the client is out of process entirely), not by
visibility: workspace re-exports the agent, environment and user-data
submodules the server reads, so the server sees those crates' surfaces
under the workspace's name.

## Scope and threat model

forge is built for **one trusted user driving their own machine**, and
several design decisions assume it. A contributor should know what those
are, and should not quietly widen them:

- **State is unencrypted and machine-local.** The redb DB and the
  captured session JSONL hold conversation content in the clear, at
  filesystem permissions.
- **Credentials come from the user's own `~/.claude*` dirs** (env
  tokens in `forge.toml`). forge reads them; it does not manage or
  isolate them.
- **Sessions are not sandboxed from each other.** One config dir, one
  process, many sessions, shared state store.

None of that is a licence to discount a security finding. It bounds what
forge currently claims, and a change that breaks one of these
assumptions needs to say so plainly rather than arrive as a side effect.

## Vision: simple, efficient, capable - Rust-native

forge is **not** a feature-parity port of Python's
`claude-agent-sdk`. Both speak the `claude` CLI's stream-json wire - the
reference contract the certified port replicates - and that is all they
share.

- **No public-API parity contract.** forge-sdk's shape is whatever
  serves forge-agent best. We don't carry Python's async-generator
  constraints, awkward method names, or types we don't need.
- **Lean into Rust.** Concurrent reads + writes + dispatch on one
  Client (actor pattern) is first-class. Channels-based APIs beat
  mutex-locked `&mut self` call sites; internal bridging is the
  library's job, not the caller's.
- **The reference `claude` CLI's behaviour is the baseline; the engine
  wire is forge's own to extend.** forge spawns an engine binary - the
  certified port by default (which replicates the reference CLI), or the
  CLI when something names it (an org or project `engine` key, a thread's
  recorded engine, or a spawn argument) - and speaks stream-json to it; it
  never re-implements the agentic loop or hits the Anthropic API directly.
  forge's host-native tool seam (`hostTools` in the initialize control
  request and `host_tool_call` requests answered by the host) is forge's
  own extension of that wire, declared only to the built-in engine
  (`engine = "forge"`); the `claude` CLI does not speak it. Byte-for-byte
  parity with the reference CLI is no longer required.

The CLI wire forge-sdk speaks is tested by forge-sdk's decode tests and
by the private port repository's own differential probes; forge no
longer keeps a replay corpus of captured CLI traces. The session
socket's contract is recorded under
`crates/forge-test-harness/baselines/socket/`.

## Hard rules

1. **The reference `claude` CLI's behaviour is the baseline.** forge
   spawns an engine binary and speaks stream-json to it: the certified
   `claude-headless` port - which replicates the reference CLI and is the
   built-in - or the `claude` CLI itself when something names it. forge's
   host-native tool seam (`hostTools` in the initialize control request
   and `host_tool_call` requests answered by the host) is forge's own
   extension of the wire: host tools are declared only to the built-in
   engine (`engine = "forge"`), and the `claude` CLI does not speak it.
   Never reach the Anthropic API directly.
2. **Stream-json wire-compatibility with `claude`.** The stream-json shapes
   forge decodes from and writes to the engine follow the reference CLI's
   wire, with forge's host-native tool extension declared only to the
   built-in engine (`engine = "forge"`). Byte-for-byte parity with the
   reference CLI is no longer required. forge-sdk's decode tests and the
   private port repository's differential probes are the enforcement
   mechanism.
3. **TDD discipline.** Failing test, run it, watch it fail, implement,
   run it, watch it pass, commit. Apply when the test shape is obvious;
   for exploratory refactors, integration tests are sufficient.
   A test earns its place only when you can name the production change
   that would break it: one test per behaviour, never per config item,
   field or acceptance criterion, and a config value needs no test. Test
   observable behaviour, not source text; a literal source-substring pin
   is not coverage. The full bar is in `forge-test-driven-development`.
4. **One logical unit per commit.** Small and reversible.
5. **No `mod.rs`.** Module files sit next to their directory
   (`foo.rs` + `foo/`).
6. **Nightly Rust, pinned.** `rust-toolchain.toml` locks a specific
   nightly date. Bump deliberately.
7. **Clippy pedantic + deny `unwrap_used` / `expect_used` / `panic` /
   `exit` / `todo` / `unimplemented`** in non-test code. The workspace
   lint tables in `Cargo.toml` are the source of truth, including which
   pedantic lints are exempted and why. `cfg(any(test, feature =
   "testing"))` code is non-test to clippy: `clippy.toml`'s in-tests
   allowances do not reach it, so no `expect`/`panic` there - and moving
   an item to `#[cfg(test)]` then meets `dead_code`, which is the gate
   being accurate rather than asking for a marker.
8. **`cargo nextest run`, not `cargo test`.** `just check` runs fmt,
   the unicode-punctuation gate, the orchestrator/thread rename sweep,
   the book's word count, clippy, nextest
   and docs in one shot,
   ending on a verdict line that names the first failing step. Its four
   independent groups run concurrently, capped by `FORGE_CHECK_JOBS`
   (default 4); `just check-serial` runs the same steps one at a time,
   for debugging. When `sccache` is on `PATH` the recipes set
   `RUSTC_WRAPPER` to the PATH-resolved `command -v sccache` path (not a
   literal name); without it they build normally. sccache
   caches compiled objects, but its Rust hits across worktrees stay low:
   sccache 0.17 hashes the compiler working directory, CARGO_* env vars
   and Rust command-line paths, so the same crate compiled in two
   worktrees misses. `SCCACHE_BASEDIRS` (the absolute target dir, omitted
   when the path contains a colon because it is a colon-separated list) is
   exported only by `eval "$(just shell-env)"`, and only on macOS with a
   usable writable cache root (other hosts or roots export nothing), for
   C/C++ path normalization, and does not change that: exporting it changed
   measured cross-worktree Rust cache hits by zero (0 hits, 28 misses before
   and after) in an isolated sccache - a private sccache directory and
   server building the same tree in two target dirs - while a same-tree
   control rebuild - cleaning and rebuilding one of those targets - gets 28
   hits. **Keep a
   worktree's `OUT_DIR` short: set `CARGO_TARGET_DIR` to a short path,
   and put no `target` symlink in the worktree.** Cargo hands `OUT_DIR`
   through the symlink, so a `target -> /tmp` link does not shorten what
   a build script sees, and a long worktree path truncates
   `espeak-rs-sys`'s phoneme file names at the end of a fixed-size
   buffer; the build then fails as "failed to run custom build command",
   which reads like a toolchain problem. The tell is the worktree path in
   its `Compiling phoneme data:` line and in the failing file name.
   In a worktree the recipes that eval `shell-env` seed the worktree's
   target before building: `scripts/check_cache.sh` clones a content-keyed
   template - compiled dependencies and native build-script output, keyed
   on rust-toolchain.toml, Cargo.toml, Cargo.lock, clippy.toml,
   .config/nextest.toml, .cargo/config.toml, client/src-tauri/Cargo.toml
   and client/src-tauri/Cargo.lock, crates/*/Cargo.toml, the vendor tree
   fingerprint, the rustc and cargo versions, RUSTFLAGS, CARGO_BUILD_TARGET,
   the resolved wrapper, the workspace tag and the OS (name, arch and kernel
   major) - into the worktree's target dir (default
   `/private/tmp/forge-cache/w/<hash>/target` for the root workspace and
   `/private/tmp/forge-cache/w/<hash>/shell/target` for the shell crate;
   set `CARGO_TARGET_DIR` to override). The template
   carries no workspace-crate or vendor-patch units and no incremental
   state, so every path package rebuilds from this tree; the first cold
   build on a machine promotes its target to the template for the next
   worktree, through a shell-env recipe or a later
   `eval "$(just shell-env)"`. A raw cargo build into the exported
   `CARGO_TARGET_DIR` does not promote itself: a later
   `eval "$(just shell-env)"` promotes that already-built idle target at
   eval time, before the command that follows, and the eval that precedes a
   raw build stamps `keyed_at` first so its build output is trusted; a
   target built after setting `CARGO_TARGET_DIR` by hand without an earlier
   shell-env has output older than the first stamp and is not trusted, so
   not a promotion source; a bare `cargo build` into `./target` lies
   outside the cache root and is never a promotion source. The recipes
   that eval `shell-env` - clippy, test, test-all, doctest, conformance,
   conformance-record-socket, doc, check-release, client-tauri-clippy,
   client-tauri-test, client-android-warnings and check-feature-configs -
   call promote at the end of the recipe, and `scripts/check_delta.sh`
   promotes at the end of a green slice. `install`, `bench`, the sweep
   recipes, `client-tauri-bundle`, `client-release`, `client-android-release`,
   `client-dev`, `engine-parity` and `engine-parity-control` neither seed
   nor promote; the `npm` build step in `client-tauri-check` is unseeded,
   though it calls `client-tauri-test`, which seeds and promotes, and
   `client-android-check`'s tauri build is unseeded while its
   `client-android-warnings` dependency seeds and promotes.
   `eval "$(just shell-env)"` promotes to the template when the calling
   worktree's key has none, then seeds the worktree's target from the
   template if the target is empty; `just seed-target` runs the seed step
   alone without building. The promotion candidate pool is the own target
   first, only when it is this workspace's cache-root target and its
   recorded key is trusted for the template key; then every cached target
   under the cache root's `w/<hash>/target` (or `w/<hash>/shell/target`)
   whose `meta` file, written by `shell-env` or `seed`, records the same
   template key and workspace and whose recorded key is trusted, dead
   worktrees before live; a target at a custom `CARGO_TARGET_DIR` outside
   the cache root is never a promotion source. A target's recorded key is
   trusted when its seed marker `.forge-seed-key` (written by `seed`) names
   that key, or its `meta` records the key with a positive `keyed_at` epoch
   and some build output under a profile root was modified at or after
   `keyed_at` - the profile root itself or its `build`, `deps`,
   `.fingerprint` and `incremental` directories, any file under the profile
   root's `.fingerprint` tree, or any file under a
   `build/<pkg>/<digest>/fingerprint` tree; the seed marker wins over the
   build-output requirement, so a freshly seeded target is a source even
   though its copied output predates its `keyed_at` stamp; without a marker,
   a target whose build output does not reach `keyed_at` is not a source.
   A target is promotable when a profile root (`debug/` or `release/`,
   including `<triple>/debug` and
   `<triple>/release`) has a `build/` directory and cargo's profile lock
   files (`.cargo-lock`, `.cargo-build-lock`, `.cargo-artifact-lock`)
   plus any top-level `.cargo-lock` are not held by a running cargo build.
   A symlinked target or a symlinked or unopenable lock file rejects the
   target as not promotable. Symlinked profile directories are ignored: a
   target with no non-symlink profile root holding a `build/` directory is
   skipped with a symlinked-profile skip line if any profile root is a
   symlink, and with the no-build-output line otherwise.
   Promote takes a non-blocking lock on each cargo profile lock file that
   exists and treats a missing one as unlocked (it never creates lock
   files); after the copy it rejects the target if a new profile root
   appeared, an absent lock file appeared, or a held lock file was replaced.
   An idle partial or failed build that has a `build/` directory qualifies;
   a running build is skipped. Promotion is best-effort: a busy or
   output-less target prints a skip line and the next candidate is tried, an
   unkeyed target is not a candidate, a per-candidate copy failure prints a
   skip line and promote stops after two copy failures in a row, while a
   disk-full or I/O copy error ends the candidate loop at once as a global
   failure, and record, strip or install failures abort the loop; any
   promotion failure leaves no template and prints a warning; when no
   candidate qualifies, the command runs cold;
   shell-env still exports the environment so the command runs unseeded
   when the cache root is usable, and on an unsafe or read-only cache root
   it prints a warning and exports nothing.
   When the cache root is usable, `eval "$(just shell-env)"` exports
   `CARGO_TARGET_DIR`, `RUSTFLAGS`, `SCCACHE_BASEDIRS` (the absolute
   target dir; it is a colon-separated list, so it is omitted when the path
   contains a colon) and the symlink-resolved `RUSTC_WRAPPER` when a
   wrapper resolves (a bare name is looked up on `PATH`; an unset or
   missing wrapper is not exported and the key records none); the wrapper's
   resolved path is part of the template key, so two spellings of one
   sccache binary share one template and just and raw paths share a
   template. The cache root is `/private/tmp/forge-cache` (`FORGE_CHECK_CACHE`
   overrides) and `just check-cache-status` reports it. `just check-cache-gc`
   is manual - nothing runs it automatically - so run it after worktrees
   end: it reclaims dead worktree targets (a dead target kept by a busy
   promotion is kept until the next run), result markers older than 14
   days (the `.ok` files under `<cache root>/results/<suite>/<key>.ok`
   written by the result gates), templates no live worktree target's
   `.forge-seed-key` names, stale staging dirs older than one day (`.tmp.*`
   under `t/` and `nm/`, and `.seed.*` under `w/*/` and `w/*/*/`, left
   behind by a promote, seed, gc rename or client npm copy killed mid-copy),
   lock-reclaim leftovers older than one day (`.lock.*.reclaim` and
   `.lock.*.stale.*` under `t/`, and `.lock.reclaim`, `.lock.stale.*` and
   `.lock.reclaim.stale.*` under `w/*/` and `w/*/*/`, left by an
   interrupted lock reclaim or seed lock), and node_modules templates
   beyond the newest two (the `nm/<key>` npm-install clones), and it never
   removes live worktree targets or the current-key templates (when it
   cannot compute the current template keys, gc skips the
   unreferenced-template sweep with a warning).
   `FORGE_CHECK_CACHE_MAX_GB` (default 25) is a reclaim target live
   worktrees can exceed until they end: when gc finishes over it, it names
   the live worktree targets and, when the current template keys can be
   computed, the current-key templates holding the space, and exits
   non-zero (the current-key holder line and the unreferenced-template
   sweep are skipped when the keys cannot be computed).
   `just script-tests` runs the suites in parallel and reuses a green
   result only while its exact inputs (scripts/**, justfile, Cargo.toml,
   crates/forge-env/src/git_command.rs, crates/forge-browser/src/host.rs,
   crates/forge-browser/src/client_application.rs,
   docs/book/ui-word-count.sh, and the versions of the tools they run) are
   unchanged; `just client-test` reuses a green result the same way, keyed
   on the whole tree, HEAD, lockfile, platform and tool versions.
   `FORGE_NO_CHECK_CACHE=1` forces a run. The cargo template cache,
   `shell-env` seeding and promotion, and the exported `SCCACHE_BASEDIRS`
   apply on macOS only; the `script-tests` and `client-test` result reuse
   applies on any non-CI host. None of it runs in CI (`GITHUB_ACTIONS=true`
   or `CI=true`), where CI keeps its own target dir and caches. With
   several worktrees building at
   once, share the cores for the compile steps: export
   `CARGO_BUILD_JOBS=4` and `CMAKE_BUILD_PARALLEL_LEVEL=4` before running
   checks in parallel (measured at five concurrent worktrees; nextest's
   test threads can stay at their default because most tests wait rather
   than compute).
   `just check-delta <crate>...` is the maintainer's review-round slice -
   fmt, the Unicode gate, both clippy feature sets and nextest for the
   named crates, plus the client's steps or the shell crate's when named.
   **CI is the gate for a pull request**: its jobs run the same step set
   and `install config: check and installed binary` compiles the
   configuration `install.sh` builds (`just check` runs with
   `--all-features`, so it never exercises which configuration enables
   what). A thread never runs `just check`, `just check-serial`,
   `just check-delta` or `just check-feature-configs`; it commits
   locally and reports the local head for the review loop, and only the
   reviewed SHA is pushed, with CI watched at it. The recipes take no
   machine-wide lock any more (removed 2026-11-29), so two local runs
   may go at once; the CEF live tests are excluded from `test-all`
   locally and run in CI's `client shell and browser host (macOS)` job,
   which a `just check-delta forge-browser` slice still boots locally,
   so that slice runs alone. Read a verdict line, not a pipeline's exit
   status - `just check | tail` reports tail's. A test that needs a real
   `SessionTask` over a controllable `claude` child
   points the spawn at `crates/forge-sdk/tests/fixtures/mock_claude.sh`
   through `forge_agent::set_test_sdk_binary` (process-wide; clear it
   after; absolute paths in a wrapper; rendezvous on the workspace's
   `Connected`).
9. **The session socket's own contract is recorded.** New wire surface
   on the session socket ships with a clean replay of
   `crates/forge-test-harness/baselines/socket/<PROTOCOL_VERSION>/`
   (`just conformance-record-socket` regenerates it deliberately; read
   the diff against the client before committing). The CLI-wire replay
   corpus, its capture mode and its redaction tooling are gone: forge
   drives the certified port and the port repository carries its own
   differential probes.
10. **Generated planning docs stay out of the repo.** Design notes an
    agent produced for one piece of work are not documentation; add the
    path to `.git/info/exclude` rather than committing it.
11. **The client's book pages are visual truth.** The book's client
    surface pages under `docs/book/src/ui/client/` - each page with the
    `web-*.html` drawing beside it - are the source of truth for every
    surface the client can currently draw. Scope is
    **current state only** - no future ideas, no aspirational sketches.
    Anything new arrives in the same PR that lands the code.

    **The workflow for a client change**, and the recommended path for
    any session that starts with one:

    1. Read the relevant `docs/book/src/ui/client/` page first to
       confirm what is currently implemented and where it lives.
    2. Sketch the change in the page - update the drawing's markup,
       its prose, and any table entries.
    3. Apply the same change in the client.
    4. Rebuild the book (`mdbook build docs/book`) and check the page
       still matches the code.
    5. Push them together, code + page in one PR.

    The page-first step forces a clear visual target before code edits
    begin, and it keeps the doc honest. When in doubt about whether a
    page reflects reality, re-read the implementation and reconcile.
12. **Diagnostics are self-serve.** The artifacts are the tracing log
    under forge's app-support `logs/` dir, the client's own frame log
    (`~/Library/Logs/<identifier>/forge-perf.log`, `<identifier>` the
    shell's bundle identifier - `dev.vedhavyas.forge` for the installed
    app), plus the JSONL session captures. Telemetry that needs a user
    to opt in is a forge bug: fix the always-on instrumentation instead
    of asking for a repro recipe.
13. **Deferred work goes to an issue, not an inline TODO.** A
    concrete-fix `TODO(<name>):` naming a specific one-to-three-line
    change is fine. "Consider adding X someday" is not: it rots,
    misleads, and has no triage view.
14. **`forge.toml` is the source of truth. Never read project state or
    any other behaviour-shaping value from the launch directory.**
    Project paths, names, accounts, log paths, settings
    paths, trust keys and file-index roots must come from `forge.toml`,
    the active session's `cwd_raw`, or other fixed values.
    `std::env::current_dir()` must not influence anything.

    The binary test: **does forge behave identically launched from the
    repo and from `/tmp`?** Any observable difference - different
    project loaded, different settings file, different trust prompt,
    different log directory, different welcome-banner cwd - is a bug.
    Cosmetic differences count. When a needed user dir (state, cache,
    home) is unavailable, FAIL the operation rather than substituting a
    cwd-derived alternative.

    Read the session's own `cwd_raw`, or look the project up via
    `Workspace::list_projects()` / `find_project_view_by_name`. The only
    env reads still allowed are ones that do not vary with launch
    directory: `$CLAUDE_CONFIG_DIR`, `$HOME` / `dirs::home_dir()`,
    `$RUST_LOG` / `$NO_COLOR`, and effort overrides like
    `$CLAUDE_CODE_EFFORT_LEVEL`.
    Spotting one of these while doing other work means fixing it on the
    spot and auditing for the same pattern; they cluster.
15. **The number is unused.** This list skipped it, and it is recorded here so
    the gap reads as deliberate rather than as a lost rule. The numbers after
    it stay as they are, because citations already use them.
16. **A scoped change must not alter anything else observable.** A
    performance fix changes only speed. A UI change changes only that
    surface. If the scoped change *requires* touching behaviour
    elsewhere, that part is a separate PR presented on its own terms
    with the behaviour effect as the headline. **A second commit is not
    sufficient**: that reads as disclosure while still bundling the
    decision.

    State at plan time what the change may and may not alter. At review
    time, ask what a user would SEE that is different, and treat any
    non-empty answer on a perf or refactor change as a blocker until it
    is split out and decided on its own.
17. **Behaviour forge depends on belongs in the text forge ships, and
    gets there through an issue, never a direct edit.** A rule living
    only in a contributor's own `CLAUDE.md` is not shipped: every other
    install runs without it, and the text reaches every one of them.

    The test has two halves and both must hold: **does forge machinery
    depend on it, AND is it unknowable from outside forge - not merely
    good advice a competent person reaches unaided?** Judge that at the
    grain of the sentence that would ship, not the principle it sits
    under, and never against text already shipped in a misleading form,
    which qualifies regardless of whether the right behaviour was
    independently reachable.

    **A third question decides what a fix can look like: who authored
    the depended-on text?** Text forge owns can be edited in place.
    Text forge inherits from the `claude` binary arrives first in the
    prompt and can be appended to but never removed, so it can only be
    addressed by forge's own text stating which instruction governs;
    quoting the inherited line verbatim creates a wording dependency
    forge does not control.

    **Establish every claim about shipped text by grep, when you write
    it.** The same instruction recurs across surfaces at different
    strengths, so read every hit, not the first; these constants wrap
    mid-sentence, so quote only what sits on one source line; and check
    each surface's own history before calling the shipped side wrong.

    **Divergence counts, not just absence - and a divergence can be the
    correct state.** The despawn trigger is the worked example. Its
    two-case wording lived in `agents__spawn`, the `agents__despawn`
    description and the charter's despawn step, while
    `ORCHESTRATOR_DELEGATION_PREAMBLE` stopped at "truly done" and the
    charter separately said "once they have delivered". The preamble's
    softness was #717's: it removed "once its work is merged" because that
    exempted every thread whose output was not a PR, and cited
    `ORCHESTRATOR_DELEGATION_PREAMBLE`'s softer wording without adopting
    it, leaving the preamble untouched, while `agents__spawn`'s old clause
    was text #717 never decided - #750 settled it, and #820 carried the
    same structure into `agents__despawn`. The purpose rule - a thread is
    despawned only once the purpose it was spawned for is finished,
    including every PR its cut produced, unless its cut closes (refused or
    abandoned, which releases its thread even while a PR is open) - replaced
    that wording on all four surfaces in the despawn-until-merged cut. An odd
    phrasing is not evidence it was overlooked; check each site's history
    rather than its wording.

    **Placement decides whether the text fires at all**, and the
    audience is a forge SESSION at runtime. The shipped surfaces are a
    SET; read all of them first, or the grep that finds nothing files a
    duplicate. Always-on
    blocks (`crates/forge-agent/src/forge_sdk_worker.rs`) carry what
    every session needs; the charter
    (`crates/forge-skills/src/spawn/orchestrator_charter.md`) and
    `ORCHESTRATOR_DELEGATION_PREAMBLE` in
    `crates/forge-workspace/src/workspace.rs` both append to an orchestrator's
    prompt; a tool description carries what a caller needs at the
    moment it reaches for that tool, while its result and error prose
    is read after it has already acted, which is where correction
    belongs; and forge delivers some text as a turn, like
    `DYNAMIC_THREAD_RESTART_NOTE`, so the search is not confined to the
    crates named here. The
    cross-project rule shows the cost: it lived only in peer tool
    descriptions, read once a peer tool was already in hand, until #733
    added an always-on copy stating it applies when you decide. The
    peer copies stayed.

    **Passing the test is not sufficient: contributor-facing text stays
    in this file.** `scripts/install.sh`'s build recipe (`--locked`, the
    provenance marker) and the unicode gate both pass both halves but
    exist only in this repo. Out for
    failing the test itself: approval-scope tables, timezone
    presentation, prose punctuation preferences, PR-body voice, commit
    conventions, release workflow. Shipped text also never names a
    user-scope skill, command or plugin, since a fresh install has none;
    the charter is guarded token by token by
    `bundled_orchestrator_charter_assumes_no_local_environment`
    (`crates/forge-skills/tests/charter_pins.rs`) and other surfaces are
    guarded unevenly, so grep for an assertion rather than assuming
    either way.
18. **The published documentation is a separate obligation from the
    UI surface pages, with a different audience.** Rule 11 owns the
    book's `ui/` pages, the maintainer's visual record. This rule
    covers the rest of `docs/book/` and the rustdoc published beside
    it, the site users read at
    https://busytools.github.io/forge/.

    **The publish is automatic and the content is not.**
    `.github/workflows/docs.yml` builds `docs/book` and the
    workspace's rustdoc - the book at the site root, rustdoc under
    `/rustdoc/` - and deploys both to Pages on every push to `main`,
    while a pull request skips the deploy. The book pages are
    hand-written markdown and none of them derives from the code, so
    a change that edits no page republishes the old description
    within minutes of the merge, with a green build and a green
    deploy beside it. Those pages are never out of date with the
    repo, and they can be confidently wrong about the code. The
    rustdoc is generated from the tree, so it tracks the code rather
    than lagging it; the obligation it carries is that the docs build
    publishes every crate's rustdoc, private items included, and the
    raw source of every file it documents, so a doc comment in a
    documented file reaches a public URL whether or not rustdoc
    renders an item for it.

    The pages, and the usual way each goes false:

    - `configuration.md` - every `forge.toml` key, its default and its
      error strings. The most exposed page in the book: a new key, a
      changed default or a reworded load failure falsifies it.
    - `install.md` - prerequisites, the CLI flag table, and the fullest
      copy of `just check`'s composition. A changed flag, prerequisite
      or step falsifies it; a recipe missing from its avowedly partial
      `just` list does not.
    - `index.md` - what forge is, the surfaces it renders, the scope
      caveats, and the pointer to the rustdoc.
    - `architecture.md` - crate count, layering diagram, crate table,
      placement guide, the view contract, the host-native tool
      families, the single-instance guard, the pointer to the client's
      surface pages. Its content is mirrored in `README.md` and this
      file.
    - `wire-contract.md` - the engine parity matrix and the session socket's
      recorded contract.
    - `contributing.md` - the short-version house rules: `just check`'s
      composition, the denied lints, the gates. A changed recipe, lint
      or hard rule falsifies it, and it is the page nobody remembers.
    - `SUMMARY.md` - when a page is added, removed or renamed. A
      deleted page is the one case CI catches, since `book.toml` sets
      `create-missing = false`. Nothing catches the deep links from
      `CONTRIBUTING.md` and `README.md`, which a rename 404s.

    `README.md` carries the crate table and layering diagram;
    `CONTRIBUTING.md` the house rules and a prose placement summary
    that links out; this file the diagram, the placement guide and the
    hard rules. Not published, same test, same PR.

    Rule 11's test, sharpened: **does the document now say something
    false about main?** Not "could it be improved". Prose that is
    merely old-fashioned is owed nothing.

    **Same PR, never a follow-up.**

    **Most changes owe the book nothing, and a rule read as owing
    something every time produces noise forever.** #744 is the clean
    example: a user-visible change to whether a question answers on the
    first Enter, which owed the visual-truth surface - then the
    separate `docs/forge-map.html`; today the composer's drawing in the
    client's pages (`docs/book/src/ui/client/web-composer.html`) - and
    touched no other book page. User-visible is not the test; a page
    reading false is.

    #751 is the other shape. Adding the seventh crate falsified
    `architecture.md`'s crate count, layering diagram, crate table and
    placement guide: four edits on one page, where stopping at the
    table leaves the other three reading false.

    **The layering diagrams differ in grain deliberately. Do not
    reconcile them.** This file draws `forge-test-harness` on
    primitives + sdk + workspace + server; `README.md` and
    `architecture.md` draw it on primitives + sdk. `forge-workspace`
    and `forge-server` are dev-dependencies of the harness, so both are
    true and neither is stale. Naming
    these documents as a set is what invites someone to make them
    agree, which would quietly change what two of them mean.
19. **Struck 2026-10-13 with the terminal.** This rule was about the
    terminal forge draws into - multiplexer detection, escape
    forwarding, the OSC 777 notification path and the OSC 9 probe
    history. The terminal crate is deleted; a windowed client owns its
    own notifications, and nothing here carried over. Kept as a number
    so citations do not renumber.

20. **`WARN` and `ERROR` are for forge's own problems.** A session's own
    work is information about that session, not a warning about forge:
    its tool call failing, its command exiting non-zero, its history
    replaying on resume. Those are `debug`, and so is any condition a
    reader cannot act on, however real it is. A git probe missing
    `origin/HEAD` on a repo whose remote was added rather than cloned is
    real, and the level still says it is not forge's health.

    **A line that does claim a problem carries what acting on it
    needs**: the session, the org, the model, the account, the path,
    whichever apply. A warning naming none of them costs a reader as
    much as no warning at all.

    **A new log site names an `event_name` and says which of the two it
    is.** A demoted level is not a silenced one: the default filter
    directives in `crates/forge-server/src/logging.rs` are where a record
    that no longer claims a problem stays readable.

21. **The web view is ONE theme built from reusable components.** The
    maintainer, 2026-09-26: *"Everything reusability, single theme. It's a
    hard project scope rule."* Not a preference, and it applies to every
    page from the home onward.

    - **One theme.** Every page reads the same token set, and that set is
      `[client] theme` in `forge.toml` - the key already exists and is what
      a second palette will hang off. A page carrying its own palette,
      its own spacing scale or its own copy of a mark is the defect this
      rule names.
    - **Reusable components.** The pages that exist are the reference for
      the page that does not. The state marks, the row, the chip, the
      band card, the hairline grouping and the live stream wiring are
      shared pieces, not one-offs. Before adding a page, name what it
      takes from the existing ones rather than re-deriving it; when it
      needs something new, build it so the others could use it too and
      put it where they can reach it.
    - **The review test:** could the NEXT page be written by reusing this
      one's pieces, or would it copy them? A second copy of a row or a
      mark is a finding, not a style choice.
    - **Prefer upstream to building, and verify what is pulled in.** A
      maintained script vendored beside the client or a maintained
      package beats writing either, because the maintenance we avoid is the
      point - the size of the web ecosystem is the reason this is a web
      view at all.
      **But upstream does not mean anything on npm:** a dependency nobody
      maintains is worse than the fifty lines it replaced, because it is
      fifty lines that cannot be fixed here. Before adding one, check it
      is genuinely maintained - a real release history rather than one
      commit, an issue tracker that gets answered, a version that is not
      years behind - and say in the pull request what was checked. A
      single maintainer is fine and often right; dormant is not. The
      project maintainer's words: *"we don't want to rely on random things.
      We want to verify, see how well it is maintained, and all that stuff...
      it needs to be genuinely good."* Reach for the framework before the
      helper, and hand-roll only what nothing maintains.
    - **Keeping all the information is not in tension with this.** A
      session page shows everything a session has - context, git and PR,
      tasks, MCP servers, processes, monitors, subagents, gotify, slack,
      schedules - because nothing here is dropped to look modern. What
      changes is the presentation, not the content.

22. **The client is gated like the Rust side, and it is a shell.** `just
    check` runs the client's steps too - the shell crate's rustfmt check
    (`client-tauri-fmt`), Prettier, ESLint on
    typescript-eslint's type-checked configs, `svelte-check`, `tsc
    --noEmit`, then vitest, then the shell crate's own clippy and tests
    (`client-tauri-clippy` and `client-tauri-test`), then its android
    warnings check (`client-android-warnings`:
    `cargo check --target aarch64-linux-android` with warnings
    denied, the thing that catches desktop-only code going dead on
    Android) - so one command decides both stacks and its
    verdict line names the first failing step. **A step change here owes
    a falsifier sweep.** Nothing derives these lists from the justfile,
    so grep `reach it`, `reaches it through` and the new step's name
    over the book's `install.md`, `contributing.md` and
    `architecture.md`, plus `CONTRIBUTING.md`, this file and
    `client/README.md` - each states the step list and the CI-reach
    claim - and over `ci.yml`'s comments, which carry the reach claim
    too; keep every list in the real recipe order. **The shell under
    `client/src-tauri/` is its own workspace root**, so the workspace's
    cargo steps never reach it; CI compiles it in the `client-tauri` job
    (its clippy and tests), and the `cargo fmt --check` job's second
    invocation carries its rustfmt check. `just check`'s
    `client-tauri-fmt`, `client-tauri-clippy`, `client-tauri-test` and
    `client-android-warnings` reach it, and the Unicode punctuation gate
    and the client's Prettier step reach it too. **CI runs each build and
    test job in `ci.yml` only when the paths it serves change**, and the
    ruleset requires two checks: the `ci-required` aggregate, which fails
    when a job whose paths changed was skipped, and the docs workflow's
    `build site`, which runs on every pull request. `just check-delta
    <crate>...` is the review-round slice; CI runs the full step set on
    the final head (rule 8).
    `just client-tauri-check` builds it in the shipping configuration
    and `just client-tauri-bundle` adds the bundles. **Denied as errors**, the
    analogue of the denied Rust lints: `any`, non-null assertion,
    `@ts-ignore`, `innerHTML`, `eval` and floating promises. **A waiver
    carries its reason, and which form it takes is not free:** an inline
    suppression comment in TypeScript is blocked by a hook in this repo,
    so a waiver there is a scoped entry in `client/eslint.config.js`
    saying why - and fixing the code so it needs none comes first. The
    `{@html}` pair in `Sprite.svelte` and `Brand.svelte` is the worked
    example of the inline form, which templates do allow.
    `client/tsconfig.json` keeps
    `noUncheckedIndexedAccess`, `noImplicitReturns`, `noUnusedLocals`,
    `noUnusedParameters` and `exactOptionalPropertyTypes`. **An unknown
    value from the wire is narrowed once, where it enters**
    (`client/src/wire/`), so every union downstream stays exhaustive and
    a variant the server adds is a compile error rather than a render
    crash; a cast at that boundary carries a line saying why. **Every
    state a page can be in - loading, empty, failed, unknown - has a
    rendering**; a page that draws a healthy state for an unknown one is
    a defect, not a gap. Accessibility is a rule rather than a review:
    semantic markup, every interactive element reachable by keyboard,
    focus moved and returned deliberately, no colour as the only carrier
    of a state, and axe over the rendered markup as a page test
    (`client/src/a11y.test.ts`) - contrast is not covered there, because
    jsdom performs no layout, so it stays a rule checked where the token
    set is. **Touch is a hard requirement, not a fallback.** The client
    runs on Android as well as the desktop. Every control a finger
    reaches takes a 44px target under `@media (pointer: coarse)` - keyed
    on the POINTER, not the width, because an Android tablet is wide and
    still finger-driven. No affordance may exist only on hover. Anything
    opened by a keyboard gesture needs a visible door for touch, and
    every overlay is pushed onto history so the hardware Back closes
    what it opened. **The design skills are picked up when the work is
    something
    a person will look at** - a page, a component, a layout, a theme, a
    mark, a drawing, a chart - **and before the code is written, never at
    review time.** `frontend-design` originates a look that has no
    drawing behind it; `ui-ux-pro-max` and its family carry the quality
    checklist, the tokens, the component specs and the identity work, and
    its UX guidelines are ordered accessibility first. **The order of
    authority is the mockup, then this standard, then the skills' generic
    guidance** - a salvaged or approved look is not re-litigated by a
    database of styles - and **that order holds whether or not they are
    installed**, because they are user-level plugins rather than
    something this repo carries: a contributor without them applies the
    checks above from this rule alone. The page reviewer's brief and the
    fan-out charters carry the order, so a thread meets it before it is
    writing. The structural comparison against the mock and measured
    geometry at 1600 and 430 go in the PR body, and a page's final word
    is the maintainer looking at it. **And the shipped app carries no
    fixture, no mock data and no dev-only default**: its only input is the
    server URL, it opens on the last address a connection was kept on and
    shows the connect screen when none does, and nothing bundled ever stands
    in for a server. The fixtures live under `client/src/dev/` and
    `client/src/dev/fixture.test.ts` builds the app and fails if one
    reaches the bundle.

23. **Upstream before building, and a minimal core on both sides.** The
    maintainer, 2026-09-29: *"keep server minimal, keep the client minimal,
    depend on upstream as much as we can, and provide as much flexibility."*
    This is project-level rather than rule 21's web-view framing: prefer a
    maintained dependency to hand-rolled code on every surface, held to
    rule 21's own bar - which lives there, so edit it there rather than
    restating it here.

    **Minimal means a small surface, not a small client.** The server
    carries what a client cannot work out for itself and nothing that
    decides how any of it appears; the catalogue carve-out belongs to the
    two-stacks section above, not to this rule, so a label the server
    spells is not a violation of it. The client carries the appearance and
    reaches upstream rather than re-deriving it. Work that widens the
    server so a client does not have to is the trade to look at hardest,
    because every view reads the server and a change there is one the
    clients have to be told about.
24. **Struck 2026-10-13 with the terminal.** The terminal was the
    reference implementation until it was deleted, and the deletion is
    what this rule's own text said would end it: a parity obligation,
    not a permanent architecture. The inventory that outlived it -
    every surface the terminal drew and how the client covers it - is
    recorded in the removal plan and its issues; a port owed at the
    time kept what it derived. Kept as a number so citations do not
    renumber.
25. **No message the CLI sends may be dropped, on the server or on the
    client.** The maintainer, 2026-09-30: *"all the updates that we are
    getting, not only for the server and the client, for both, is that we do
    not want to drop any message updates coming from CLI. Every CLI, every
    message... No message should be dropped on the server side and also
    on the client side as well when it is rendering. If we are dropping
    it, rather, show them. When I notice that, I will ask you what it
    is. We can look back in the transcript and we can find a better way
    to represent that."*

    **The default for a frame with no vocabulary is to draw it as
    itself, not to drop it.** A frame that arrives and draws nothing is
    indistinguishable from a frame that never arrived, and a reader
    will assume the second. A frame drawn plainly is odd on screen and
    can be improved; a frame dropped is a silence nobody can act on.

    **This is a rendering obligation, not a promise to render well.**
    The rule exists so the gap is visible, and finding the right shape
    for it is the next question rather than this one. So an unknown
    frame gets a row, and the row is allowed to be ugly.

    **A filtered frame is a drop.** `filter_map` returning `None`, a
    `retain`, a placeholder string standing in for content, an arm with
    no matching case: each of those is this rule's subject whether or
    not the code calls itself a filter.

    **Rows are never skipped either.** The maintainer, 2026-10-08: "rows must
    never be skipped, either on the client or on the server. Everything
    should be shown to me, so that is how I know if a row looks off -
    that means it is new, and I need to capture the style for it; if
    not, the existing one, then it is already stylized." A new kind of
    row drawing plainly is the mechanism working, not a gap: seeing it
    is how its style gets designed, and a skipped row is a style nobody
    knows is missing.

    **The read path and the live path are one obligation.** The same
    message arrives once as a frame and once replayed from the
    transcript, so a transform that rewrites content on one side and
    not the other is a defect of this rule as much as a missing arm is,
    and it is the harder one to see because both sides look complete
    from where you are standing.

    Audience: everything that draws.
26. **One feature, one issue, one fix, one shot: a work cut lands
    whole.** The maintainer, 2026-10-11: *"one feature, one issue, one fix,
    one shot. I do not want intermediate steps... they should start up a
    dev stack for that same reason, because I want end to end."*

    **A work cut - one feature, one issue, one fix - lands whole: one
    branch, one review, one look, one merge.** Never sliced into
    pieces that land one after another; no intermediate step is shown
    or merged on the way. The look is the one that cut is owed: a
    feature waits for the user's own look before merge; a fix merges
    after the review loop, whose rules the shipped `forge-review-loop` skill
    carries. A plan that sequences the cut as
    "land A, then B, then C", and a first PR that lands part of it
    while the rest waits behind, are both this rule's subject. A cut
    that genuinely cannot land whole is decided with the user BEFORE
    anything is cut down - a smaller PR followed by the rest is the
    failure this names.

    **A slice is reviewed wrong as well as late.** Feedback on a piece
    arrives after part of the cut has merged, each intermediate
    landing spends a review round on a state nobody wanted, and the
    whole is never exercised end to end. The review page's a/b/c plan
    and the board's original landing in pieces are the two cases that
    produced the rule.

    **The dev stack exists so the whole cut is exercised end to end
    before it lands** - for the feature-scale web work that skill is
    scoped to (`.claude/skills/dev-stack/`); every other cut still
    lands whole, without a stack. Rule 11's same-PR book obligation
    rides the whole cut too: the page lands with the thing it
    describes, not with the first slice of it.

27. **A PR that deletes a subsystem carries its orphan sweep.** Grep the
    open issues for the subject before the removal lands -
    `gh issue list --state open --search '<subject>'` - and read every
    hit. An issue whose defect died with the deleted machinery closes in
    the same cut, naming the removal. One whose defect outlives the
    subject is re-pointed in the same cut, at the surface that now
    carries it. One whose subject survives is left alone. The 2026-10-14
    sweep found a dozen issues whose subject had died with the terminal
    removal and stayed open because no closer named them.

28. **A skill forge ships is part of the binary: change the ASSET, and leave
    what the engine serves byte-identical.** The handoff skill is
    `crates/forge-skills/src/handoff/SKILL.md`, embedded with `include_str!`.
    The claude-headless port pins `forge-skills` at a git rev and serves the
    105 shipped skills as built-ins, materialising them under its own temp
    base, so on that built-in engine forge installs no skill directories at
    boot. A session on `engine = "cli"` runs the reference `claude` CLI
    instead and gets no shipped `forge-*` skills on disk: forge writes none,
    and the sweep removes earlier copies. The sweep runs at every boot: it
    removes any directory at `<config_dir>/skills/<name>/` for a name in the
    shipped and retired catalogues (the 105 shipped names plus the 19
    retired names) whole, including anything inside it, and leaves entries
    at another name and symlinked or non-directory entries at a catalogue
    name alone; if `<config_dir>/skills` itself is a symlink or not a
    directory, nothing is swept and one warning names it. Editing one of
    those on-disk copies is not a fix: the engine serves the embedded
    catalogue instead, and the copy is swept. Every skill forge ships follows
    the same rule: the asset under `crates/` is the source of truth and moves
    in the same change, and a skill-text change in this repo reaches the
    engine when the port moves that pin and the binary is rebuilt and
    installed; any test that pins the shipped text moves with it; pins guard
    clauses that must not silently drop, while new prose is guarded by the
    shipped-surface and reachability rules or by a behavioural check, not by
    asserting every sentence. **The shipped agent definitions follow the same rule**:
    `crates/forge-skills/src/agents/*.md` is the source of truth,
    `install_agents` compares `<config_dir>/agents/forge-*.md` byte for byte
    and rewrites what differs at boot, and the install test fails when an
    installed copy is not the asset's exact bytes. **The installed copy matching is not the fix taking
    effect**: the running server rewrites it from ITS OWN embedded bytes at
    boot (`Replaced`), so until a binary built from the new asset is installed,
    a restart reverts the file. The asset edit plus the release that ships it
    is the whole change; a restart is a no-op only once that build is
    installed (`InstallOutcome::Unchanged`). Where a skill is the
    maintainer's own text plus forge additions, keep those clauses verbatim -
    `the_shipped_skill_keeps_the_whole_handoff_procedure` pins them - and add
    the forge rule as an override section rather than rewriting those
    sentences.

29. **A change to what forge can do moves the `settings__*` tool text and the
    book's `configuration.md` in the same change.** The maintainer, 2026-11-02:
    *"whenever anything is changed in forge, automatic, new additions, or
    removing old things, the same should be updated on the settings page as
    well. They go hand in hand."* The settings page that quote names was
    removed on 2026-12-04; its two surfaces are now the tool family and the
    book. A new config key, a removed key, a new or removed model, voice,
    provider, connector, or any other setting-shaped fact arrives with the
    surface that names it to the agent and the reader: `settings__index`
    carries its type, state and effect class, `settings__get` its effective
    value (the built-in included when the file does not set it),
    `settings__set` and `settings__unset` state its refusal in the loader's
    own words, and
    `configuration.md` carries the key, its Default column and its error
    string, with a removed key taken off both. A key that exists only in
    `forge.toml` is half-shipped.

30. **Every design or UI change says what it does on every client forge ships,
    and the review checks each one.** The maintainer, 2026-11-04: *"Every
    design or UI change must say what it does on every client Forge ships,
    and the review checks each one, not just the web layout."* The clients
    forge ships today are the **desktop app** (the macOS bundle) and the
    **Android app** (the release APK from `just client-android-release`),
    both built from the shell in `client/src-tauri/` over the page in
    `client/src/`, and the **web client** (that page staged by `just
    client-web-release` and served from the web image). The change states its
    effect on each in the PR body - a surface that is desktop-only, a control
    that is touch-only, a layout only the web client draws - and the review
    checks each one rather than judging the web layout alone. **The list
    moves in the same change that adds or removes a client**: a stale list is
    how a new client ships unconsidered.
31. **No backward-compatibility machinery; a skew warns, then continues.**
    The maintainer, 2026-11-20: forge maintains no backward compatibility. A
    wire change replaces the old shape and bumps `PROTOCOL_VERSION`; it does
    not dual-send, version-gate a branch, or carry a shim. A client and server
    a version or two apart are expected to keep working where the wire
    tolerates it - missing fields default, unknown fields are ignored, and
    the skew is drawn as a warning on the home and the seat - and to fail
    loudly at the point an actual type or shape differs: the client errors,
    and the server refuses the frame it cannot read, so the user can restart
    whichever half is older. Passive tolerance in decoding is the design, not
    compatibility code. An explicit version-gated behaviour found in the tree
    is reported to the maintainer for approval, never removed unilaterally.
32. **A subscription is a stream: one answer per ask, then updates only.** A
    client-requested read gets one answer, and a subscription never re-reads
    itself. Server-initiated pushes are whole records answering no ask and
    consuming no ask mark (protocol 57's `push: "session"` and
    `push: "replacement"` snapshots), and they change nothing in this rule:
    after that a view applies the frames it receives, pushed record or patch
    or update, and never answers one by re-subscribing to the whole subject.
    A whole re-read is allowed only on an explicit user refresh, a reconnect,
    a frame that says the client lost data, or a bounded loss repair - and
    even then it is bounded, so a stream of frames cannot become a poll. A
    frame that already carries data
    (a task set, a settings row, a status line) is applied from the frame;
    re-reading to learn what the frame already said is the defect this rule
    names. Measured
    2026-11-25: with the board held by the session rail, one whole board
    read is ~3 MB at ~0.39 reads/s (~4.2 GB/hour of active page time), and
    the home ~198 KB at ~1.8 reads/s (~1.3 GB/hour), all on one client
    socket.

33. **Fix the fundamental cause; no temporary fix followed by a permanent
    one.** The maintainer, 2026-12-11: *"I don't want temporary fixes
    followed by a permanent fix. If there is a durable fix, fix it right
    now. If there is any temporary fixes that you're doing, don't do it...
    We always try to fix the fundamental fix. If it's too big, then you let
    me know, we can scope it up... we are always going to do fundamental
    fixes."*

    A cut either removes the cause or does not land. A stop-gap that damps
    the symptom while the real fix waits is not a smaller first landing; it
    delays the cause being fixed and is the failure this rule names. When
    the fundamental fix is bigger than the original ask, surface the size
    and scope it WITH the maintainer - never ship the dampener in the
    meantime. A defence that is correct on its own is not a temporary fix:
    the test is whether it would still be the right behaviour once the
    cause is gone.

    This does not repeal rule 26: the cut still lands whole. It decides
    what the cut contains - the cause, plus only those behaviours that
    stand on their own.

34. **Every release gets a regression sweep, and every regression finding
    carries its reproduction.** After a release ships, sweep every commit
    in the range from the previous release to the shipped head before the
    next release. Only a release too small to carry a regression skips the
    sweep, and the skip is stated on the board. The sweep is read-only and
    runs with fresh lenses - reviewers holding no context from the cuts'
    own reviews - over the code, the tests, the claims in pull requests
    and commits, and live probes of what the release shipped: the
    installed server and client, the release assets, the running log and
    the wire. Each finding is checked against the shipped head by the
    sweep itself; one that cannot be anchored is labelled speculative
    rather than reported as a regression.

    **The orchestrator opens the sweep itself, without waiting to be
    asked.** The trigger is the new version installed AND the running
    server restarted onto it - not `just release` completion. Once both
    hold, the orchestrator spawns the `v<version>-regression-sweep`
    thread over previous-tag..shipped-head. The thread's subagents test
    the shipped features live against the running stack rather than code
    lenses alone, and the thread writes its report as a reviewable HTML
    document under the project documents directory at
    `reports/YYYY-MM-DD-v<version>-regression-sweep.html`, following
    `forge-document`, and hands it to the maintainer with
    `documents__hand_off`; the git-excluded
    `docs/superpowers/reports/*.md` stays only a working copy.

    **No finding is a regression until its reproduction proves it.** The
    reproduction is the failing test, command or probe output that shows
    the defect at the shipped head and not at the previous release. A
    finding that cannot be reproduced stays labelled speculative. A
    regression's fix cut starts from that reproduction as its
    failing-first test and lands through its own cut; the sweep itself
    edits nothing. Nothing found is dropped: each finding opens a fix cut
    or is filed on the board.

## Claude Code worktree interop

Non-guessable external conventions, recorded so forge does not reinvent
them:

- `--worktree [name]` defaults to in-repo
  `<repo>/.claude/worktrees/<name>/`, not a sibling dir. forge matches.
  `<repo>` is the main working tree, the first entry of
  `git worktree list --porcelain`, so a project that is itself a linked
  worktree gets its threads' worktrees under the MAIN checkout, not under
  the project path (measured on 2.1.280, #2460). A repo kept in a separate
  git dir is NOT a supported thread layout: git names its admin dir as the
  main worktree, and forge follows git's answer rather than guessing a
  checkout it cannot derive.
- `EnterWorktree` / `ExitWorktree` are built-in tools the model can
  call; a thread is pinned to its spawn location and forge blocks both for
  it. `forge-tools`'s `native::worktree` is the EnterWorktree/ExitWorktree
  tool family plus the git worktree engine the `claude-headless` port
  calls; the workspace's own thread worktree paths live in
  `forge-env::worktree` (`worktree_base`, `ensure_worker_worktree`,
  `discard_worker_worktree`).
- `AgentInput.isolation: "worktree"` is Claude's native auto-worktree
  for Task subagents, separate from forge's own worktree path - the
  workspace's thread worktrees and the `native::worktree` tools.
- The wire envelope carries `worktree: {name, path, branch,
  original_cwd, original_branch}`; hook events `WorktreeCreate` /
  `WorktreeRemove` are first-class.
- `.worktreeinclude` (repo-root, gitignore syntax) is the convention for
  copying gitignored files into a new worktree.
- `worktree.baseRef = "fresh" | "head"` picks origin/HEAD vs local HEAD.

## Style + Rust idiom

- **Attributes are rare; default to none.** `#[non_exhaustive]`,
  `#[must_use]`, `#[allow(...)]`, `#[deprecated]` and `#[doc(hidden)]`
  need a specific documentable reason. Nothing here is a published API,
  so a compile break on enum or struct evolution is the point rather
  than something `#[non_exhaustive]` should paper over. An `#[allow]` on
  production code is dead-code or stale-lint debt: fix the cause and
  drop the marker. Where one is genuinely warranted, it carries a
  one-line reason.
- **Channels-based APIs over `&mut self`.** For types used across tasks,
  expose channels or `&self` methods rather than forcing a Mutex or
  actor wrapper on the caller.
- **Errors:** `thiserror` for library error enums, `anyhow` at binary
  and orchestration boundaries. No `unwrap` / `expect` outside tests.
- **Subprocess:** `tokio::process::Command` for streaming I/O,
  `cmd_lib` for fire-and-forget shell.
- **Tracing only.** Never `println!` / `eprintln!` in library code;
  binaries may use `eprintln!` only when tracing itself failed. Which
  level a site takes is hard rule 20.
- **Comments earn their place.** What the code does, never. Why, only
  when a reader would otherwise ask and cannot infer it from names or
  surrounding code. Non-obvious gotchas, external constraints and API
  quirks are exactly what comments are for.
- **No unicode punctuation.** Em-dashes, en-dashes, horizontal bars and
  curly quotes are rejected by `just check`. Where a codepoint is
  functionally required, use the escape form (`"\u{2014}"`). The
  ellipsis U+2026 is allowed - it is a real truncation glyph a view uses.

## Releases

`just release <version>` is the whole release, and running it is the
maintainer's act: it bumps the workspace version and the client's own
manifest to the same number, commits and tags them together, installs the
server binary first, through `install` (the same `scripts/install.sh`
`just install` runs), installs the client over `/Applications/forge.app`,
stages the Android release APK and the web archive, then pushes `main` with
the tag and publishes the GitHub release with every asset the update path
reads. One number and one tag name every half.

**The recipe refuses to start unless the tree is clean, on `main`, and
`HEAD` equals `origin/main` after a fetch.** Everything it builds, tags
and installs comes from the commit it checked, so a stale local main
cannot produce a release labelled with code it does not contain.

The server install goes first, so the client's refusal - the one that
names `just client-release` as its recovery - cannot leave the binary
behind. It is unconditional and fails rather than skipping: an install
that cannot complete aborts the recipe with the tag cut and no OK line,
and each half re-runs alone with the tree still at the tag (`just
install`, `just client-release <version>`,
`just client-android-release <version>`, `just client-web-release
<version>`); a release whose tag was cut but not yet pushed finishes with
`just release-push-guard <version>` (the destination-anchored push, never
a raw `git push`) and then `just publish <version>`, while one whose tag
was already pushed finishes with `just publish <version>` alone; a
fresh `just release` refuses on the existing tag. The push and the publish
come last, because they are the only irreversible steps.

The client bundle is the app alone
(`--bundles app`), so no disk image is mounted and no Finder window
opens. A Developer ID build is notarised and stapled before the swap, and
the updater tarball is packed from the stapled bundle; the secret half of the
credential, the Apple ID and app-specific password, comes from `APPLE_ID` and
`APPLE_PASSWORD` or `~/.tauri/forge-notary.properties`, never the repo (the
team id is not secret). A client running from
the installed bundle is quit first, and
refused rather than replaced if the quit does not take: replacing a live
bundle underneath itself is the one way this fails quietly. The
bundle also carries the update tarball the desktop updater installs from,
signed with the minisign keypair under `~/.tauri/` that the client README
documents (nothing in the repo) - losing that private key ends updates
for every installed desktop, which would then need a manual reinstall onto
a new key. The signed pair is read back against the pinned pubkey before
anything is swapped in, the way the Android half reads its APK's signer
back. `client-android-release` then stages the release APK: arm64,
release-signed from the local keystore the client README documents
(nothing in the repo), at
`client/src-tauri/target/release/bundle/android/forge-<version>-arm64.apk`.
It fails rather than skipping when its toolchain or keystore is missing,
and reads the version, the ABI and the signer back off the built APK, so
one that never built, or was signed by anything else, cannot read as a
released half. `client-web-release` stages the web archive at the bundle
root, and then `publish` writes `latest.json` - the manifest the desktop,
the phone and the web half each read - and creates the release with the
five assets. The tag push also triggers the image workflow, which builds
the web client's image from the same tree and publishes it to ghcr under
the release version and `latest`. `just check-release`
and `just check-feature-configs` gate the recipe because `cargo install`
builds in release mode and would otherwise find the error after the tag
exists. The second is the one that compiles the configuration `install.sh`
builds; `check-release`'s `--all-features` enables the test-only features
that build leaves off.

**A release gate must be deterministic and bounded.** No model-driven,
stochastic or unbounded check may sit on the release path; a check of that
shape belongs in its own cut's review.

## Workflows in skills

- `.claude/skills/agent-portfolio-review/` - the monthly review of the
  shipped agent portfolio: it re-reads the ledger, the transcript evidence,
  the current assets, runs the parity test for any
  changed agent, and records every decision in
  `reports/agent-portfolio-ledger.md` under the project documents
  directory (the derived per-project directory beside the transcripts and
  memory, defined in `docs/book/src/configuration.md` under
  `document_roots`). The
  orchestrator owns the monthly cron created with `cron__create` and recreates it
  when the skill's own check finds it missing or stale.
- `.claude/skills/model-portfolio-review/` - the monthly review of the STT
  and TTS models: it explores and benches transcribing and speaking candidates
  (the cleanup role is measured as the live normalizer and switched by its
  key; its sweeps refresh the feed and fetch candidates), and records every
  cycle in `reports/model-portfolio-ledger.md`
  under the project documents directory. The orchestrator owns the monthly
  cron created with `cron__create` (schedule `30 15 1 * *`) and recreates it
  when the skill's own check finds it missing or stale.
- `.claude/skills/dev-stack/` - the per-feature scratch stack: a second
  `forge` under `/tmp` with its own config, ports and store, plus a dev
  client pointed at it, for feature-scale work the maintainer verifies
  before merge.

  **A look door is not ready until the surface has been DRIVEN and the thing
  the maintainer is meant to judge has been seen rendered.** A page returning
  200 and a forge answering a WebSocket upgrade with 101 prove the transport
  and nothing else: a scratch store starts empty, so the session page connects
  perfectly and draws a blank conversation. Seed the stack with whatever the
  feature needs (the skill's own step 8), open the route the person will open,
  and confirm the content is there - the rows, the state, the brief - before
  saying a door is up. Say which of the two you checked: "the ports are
  listening" is not a door, "I opened it and the table draws both halves" is.
  The maintainer, 2026-10-27, after two doors opened on blank pages: *"Do you
  not check for yourself before you ask me to verify?"*

## The claude-headless port

forge drives the `claude-headless-rs` port as its certified built-in
engine; the `claude` CLI remains the reference the port replicates. This
project's orchestrator owns the port since the handover of 2026-11-29.

**The `claude` CLI is the reference; byte-for-byte parity with it is no
longer required.** Every divergence found in the port is fixed by
replicating the reference's observed behaviour - its source, its wire
frames, its paired probe - and merging that reproduction. We do not invent
behaviour, do not improve an oddity the reference has, and do not accept a
known residual without the maintainer ratifying an exemption (today only
EX-1..EX-4). The host-native tool seam (`hostTools` in the initialize
control request and `host_tool_call` requests answered by the host) is
forge's own extension of the engine wire, declared only to the built-in
engine (`engine = "forge"`); the reference CLI does not speak it.
The maintainer, 2026-11-29: *"We are not going to invent anything, we are just
going to simply replicate what Claude CLI does and then merge it. This goes
for all the fixes on the port."*

**The batch loop and the completion bar (the maintainer's process,
2026-12-01).** Port work runs as a continuous cycle. Each batch is one landing
unit - one branch, one review (the verifier's full-net pass), one merge to the
trunk; rule 26's cut is a feature, issue or fix, and a batch is the unit that
carries its rows whole. The loop's batches are separate landings by the
maintainer's design, not one cut sliced.

- **Convergence runs continuously and never waits on a verification run.**
  A standing convergence thread widens the instrument net (the differential
  probe set), finds divergences at the installed artifact and on a trunk
  build, and files each as a board row
  under the port epic; its probe branch composes with the batch like a fixer
  branch. Its mandate is the standing goal (board row `2060a6b9`): widen,
  find, file; it never fixes port behaviour. The verifier gates the install,
  not this work.
- **Fixers close rows on their own branches**: one fixer per row, or one per
  area when rows share files; each branch comes off the port trunk's head at
  dispatch, carries one GPG-signed commit per row naming it, and is pushed to
  the port repository. The fixer thread dispatches its row's edit to the
  implementer family like any other thread - one bounded slice per row, one
  GPG-signed commit per row - and runs the row's targeted probe or build; the
  single-row fixer is not an inline-edit exception. A row is green when the
  fixer's own targeted probe or build for it passes; fixers never run the
  port's full gate or the sweep.
- **The batch is cut when convergence reports the net fully captured** and
  every known divergence has a green fix. "Known" means the open rows under
  the port epic plus `FINDINGS.md`'s ledger (the live record; the `.gate`
  `QUEUE.md` is the transfer-time list, and its header still says "Live
  list", which predates the board). The orchestrator declares
  the cut. From that moment the batch carries every known port change - never
  a subset, and never a second batch for something already known.
- **A dedicated convert thread composes the batch** (the role the maintainer
  named): it merges the fixer branches into `port-batch-N` in a fresh gate
  worktree (a detached worktree of the port repo used only for the
  composition), runs the port repository's full gate once on the composed
  head (the README's "full gate", run in the README's order: `just check`,
  `just rig`, the eight `tools/diff.mjs` scenarios, the golden probes, the
  stdin differential, `just parity` and the request gate), builds the release
  candidate with a fresh compile-time nonce, and checks the candidate against
  a scratch prefix. That one gate run
  is the port's exception to rule 8's "a thread never runs `just check`": the
  convert thread is the orchestrator's delegate for it, and fixers still never run
  it. The recipe is the port README's "Installing a candidate": `just
  install-candidate <nonce> <prefix> <target_dir> <record>`, positional; the
  prefix is the executable FILE, not a directory; the real prefix needs
  `CLAUDE_HEADLESS_INSTALL_CONFIRM=1`; the build id must equal the source
  digest over the tree. It hands the orchestrator and the verifier the candidate
  path, its sha256, the nonce, the composed head SHA, the gate log and the
  fixer branch list. The convert thread is not the verifier.
- **A different, independent verifier** - one that wrote none of the batch's
  fixes and is not the convergence thread - runs the full net at the
  candidate binary. The full net is the differential sweep over every probe
  that runs both binaries (`PORT=<candidate path> node
  tools/probes/sweep.mjs`; its `--list` is the definition; the sweep's
  default is a debug build, so the path is always bound), at
  `TMPDIR=$(getconf DARWIN_USER_TEMP_DIR)`, with every red rerun in isolation
  and explained. That candidate-SHA verdict is the install
  gate: clean lets the orchestrator push the batch to the port's trunk and install
  it; a red blocks the install, and the batch is re-composed with the fix and
  re-verified (a cut lands whole; a broken cut is not deferred). After the
  install the verifier runs the same net at the installed artifact; a red
  there becomes a row for the next batch - the batch has landed, so the
  finding goes forward - and the completion bar stays unfulfilled. The
  verifier never fixes, merges, pushes the port's trunk, or installs. The
  batch process lands no pull request - the batch is pushed to the port's
  trunk - so this full-net verdict is the port's review gate, by the
  maintainer's process; the shipped `forge-review-loop` skill's loop governs
  thread PRs and does not apply to a port trunk push.
- **Once the batch has landed, everything found from then on waits for the
  next batch**: the issues its verification surfaced and any divergence
  convergence files afterwards. A finding that arrives before it lands (a
  candidate red) re-composes the batch instead. The next batch carries
  exactly those findings and nothing older (anything already known at the
  previous cut rode the previous batch). Then run again.
- **The orchestrator does not merge branches or build candidates itself**: it
  dispatches, checks the evidence, and pushes and installs on the verifier's
  clean verdict. The maintainer's standing authorization covers exactly that
  push to the port trunk and that install - nothing else.

**The completion bar.** Convergence keeps expanding until every axis of the
reference's headless `-p` surface (the pinned `claude` 2.1.280) has either a
paired probe or a recorded reason it cannot have one, barring the
maintainer's ratified exemptions (EX-1..EX-4, defined in the port's
FINDINGS.md; the replicated-by-design SF-1..SF-6 are not issues).
Porting is done only when an independent convergence round (one that wrote
none of the fixes under test) finds ZERO issues - no open divergence row
under the port epic, and no axis left without a probe or a recorded reason -
and an independent verification finds
ZERO issues - the full net matching at the candidate and the installed
artifact, every red explained. Until both are zero, no session may state
that no porting work remains. The maintainer, 2026-12-01: *"the
convergence should keep expanding until it has fully captured everything"*
and *"convergence should give zero issues, verification should
give zero issues, and that's when we can guarantee you say there is no other
porting work to do. All the things have been ported."* And on the flow:
*"all the port changes in one batch, verify them in an individual worker,
convert them in a different worker, and then if you have any more issues that
came out of it, those should be the only issues that came out of it, and then
run again and do another batch."*

The port repository's own README and `FINDINGS.md` travel with it and are
authoritative for its mechanics; the paths named here are machine-local, and
a move takes the port's own docs along.

The transfer record, the transfer-time queue and the convergence checklist
are at `~/Projects/.gate/logs/port-verify-404493f2/`. The port's trunk is
`origin/main` in `~/Projects/claude-headless-rs`, which is a **bare
repository at its root** - never edit that directory in place; work in a
worktree, and read its docs from `origin/main` (`git -C
~/Projects/claude-headless-rs show origin/main:README.md`, and
`origin/main:CLAUDE.md` for the working rules, including the paired-evidence
requirement); the bare repo's root still carries a stale working tree on the
`compose` branch. The certified artifact restores in one command from
`~/Projects/.gate/artifacts/claude-headless-certified-404493f2`.
