# Architecture

Twenty-two crates, layered so the dependency graph stays acyclic.

```
forge-primitives      leaf: data shapes + the ask seam; no logic, no I/O, no async
forge-capture         leaf: microphone capture, depends on no forge-* crate
forge-skills          leaf: the shipped assets and skill runtime, depends on no forge-* crate
forge-dictate     ->  capture + primitives
forge-tts             leaf: speech synthesis, depends on no forge-* crate
forge-system-one  ->  tools (decision-model client + its host-native tool family)
forge-terminal    ->  primitives + tools (the PTY and screen model + its host-native tool family)
forge-supervise       leaf: subsystem supervision, depends on no forge-* crate
forge-mcp         ->  primitives (the external MCP client)
forge-paths           leaf: machine-local path helpers, depends on no forge-* crate
forge-env         ->  primitives (live environment probes)
forge-userdata    ->  primitives + sdk (on-disk Claude user data)
forge-gateway     ->  primitives
forge-tools       ->  primitives + skills
forge-sdk         ->  primitives + paths
forge-agent       ->  primitives + env + userdata + sdk + gateway
forge-store       ->  primitives + paths + agent + env + userdata + dictate
forge-workspace   ->  primitives + agent + env + userdata + sdk + dictate + tts + system-one + terminal + gateway + tools + supervise + skills + browser + store
forge-browser     ->  primitives + paths + supervise + tools
forge-server      ->  primitives + workspace + browser + supervise
forge-test-harness->  primitives + sdk
forge-dictate-bench -> dictate + tts + workspace   (dev-only; nothing runtime depends on it)
```

| Crate                | What it owns                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `forge-primitives`   | Every type that crosses a crate boundary: message envelopes, content blocks, hook and permission payloads, IDs, render-side view structs. No logic, no I/O, no async - with one recorded exception, the ask seam's two traits (`AskSource`, `AskSink`), which are stateless signatures kept here because the host and every ask source must both name them.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `forge-capture`      | Microphone capture: the input device, the input plan, the downmix and resampler, and the mono model-rate audio a host reads from it. A leaf: it depends on no forge-* crate and knows nothing about a host, a take or a wire, so a client's own shell captures through it and `forge-dictate` takes its sample rate.                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `forge-skills`       | The shipped assets and the skill runtime machinery: the 105 skills (including the handoff, wizard and review-loop skills), the 34 agent definitions, the wizard's template and the orchestrator charter, with the tables that name them, plus the `runtime` module's skill catalogue, prompt derivation, materialisation, listing renderer, command rows and overrides that the claude-headless port consumes (the port pins this crate). Materialisation reads `CLAUDE_CODE_TMPDIR`/the temp dir and the clock, and the repository check runs `git`. It depends on serde_json only and stays a leaf with no forge-* dependency, no installation, no path policy and no persistent state; `forge-workspace` carries the agent installer and the skill sweep and re-exports the tables. |
| `forge-dictate`      | The dictation primitive: audio in, text out. Owns its model files, speech recognition and transcript normalization, and takes audio as mono frames a host pushes in. Its forge-* dependencies are the capture leaf, for the sample rate, and `forge-primitives`, whose types its host trait crosses on; the leaf rule's intent is no workspace or server coupling, not no primitives. It knows nothing about the program embedding it.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `forge-tts`          | The speech primitive: text in, audio chunks out. Owns the Kokoro-82M engine (ONNX Runtime in process, with Misaki and its bundled espeak-ng for G2P), the model files a speaking model is made of, sentence splitting and the utterance bound. A leaf: it depends on no forge-* crate and knows nothing about a seat, a tool or a wire. |
| `forge-system-one`   | The System One decision-model client: the `[systemone]` config shape, the wire question/answer types and their validation, the HTTP call with its timeout and error mapping. Its `tools` module is the systemone host-native tool family - the decision tools, the facade trait, and that trait's production implementation (the workspace constructs it over the boot-built client). A leaf but for `forge-tools`, and its types stay there for consumers to import. |
| `forge-terminal`     | One terminal per seat: the PTY, the screen model and the read loop, the OSC 133 scanner and the shell integration scripts, the text extractor, the attach repaint, and the state classifier. `alacritty_terminal` is its only terminal dependency; the event loop is forge's own because the client's stream is the raw bytes and that loop consumes them. Its `tools` module is the terminal host-native tool family, and the only seat fact it carries is the caller's slot. A leaf but for `forge-primitives` and `forge-tools`, and beyond that it knows nothing about a socket or a session - the workspace keys it by the slot, the server carries its bytes, the client draws them. |
| `forge-supervise`    | Supervision for forge's long-lived background tasks: one registry that starts a member's future, restarts a death with bounded backoff, refuses to resurrect a deliberate stop, and answers a snapshot of what is running. A leaf: it depends on no forge-* crate, and a member's own loop stays in the crate that owns it. |
| `forge-gateway`      | The account pool: one backend per provider token (credential resolution, the usage probe's HTTP and payload mapping), plus account selection by declared models, account health, probe scheduling and backoff. Depends on forge-primitives only; the `claude-code/<version>` user agent and TLS-trust plumbing arrive through the host port forge-agent implements.                                                                                                                                                                                                                                                                                                                                                                                                          |
| `forge-mcp`          | forge's external MCP client: the server config load, normalization, policy, status rows and `McpHost` lifecycle (`config`); the stdio and remote transports - SSE and streamable HTTP - with their schema and stream layers, and the WebSocket client its ws transport uses (`transport`, `websocket`); the `Client` enum over stdio, remote and WebSocket, input-required replay, the call watchdog and cancel, and pagination (`client`, `list`, `call`); the `mcp_call` and `control_read_resource` control path, the tool catalogue surface, `ToolDisplay`, the `headersHelper` runner and the staged `mcp_call` envelope (`control`, `control/staged`); URL elicitation over the `-32042` JSON-RPC error with its context and roots (`elicitation`); the resource handlers and the five MCP glue tool schemas (`ListMcpResourcesTool`, `ReadMcpResourceTool`, `ReadMcpResourceDirTool`, `RefreshMcpTools`, `WaitForMcpServers`) in `resources`; the MCP skills extension (`skills`); the ToolSearch schema, matcher and empty-result guidance (`deferred`); the wire names, server capability checks and tools-changed supervisor (`tools`); status-error redaction (`redact`), the image pipeline (`image`) and the pure helpers (`support`). It carries no host of its own: everything it cannot work out itself arrives through the `host` seam (`SettingsHost`, `ChildEnvHost`, `HttpHost`, `ControlBridgeHost`, `HookHost`, `SessionHost`, `SkillsHost` and `StderrHost`, the host's stderr sink, carrying the reference's raw stderr sentences and the crate's own diagnostics (the settings-load failure, the dropped over-deep JSON payload report and the JSON parser-unavailable report), composed as `Host`; `McpHost::new(host)`, `McpHost::connect(host, specs, user_agent)`, `McpHost::launch(host, ...)`). External servers only: the crate carries no in-process SDK-server transport and no JavaScript-formatting JSON layer. Depends on `forge-primitives` and no other forge-* crate, and no workspace crate depends on it yet. The `claude-headless` port has not switched to it: its own `src/mcp.rs` still carries its client until the port adopts it, replacing its `src/mcp.rs` with a facade over `forge-mcp`. |
| `forge-paths`        | The machine-local path helpers: forge's app-support base (the logs, the single-instance lock and the state store sit under it), the config-dir digests the lock and the store key on, and the CLI layout's `projects/` join for a caller that already holds a resolved `config_dir`. A leaf: it depends on no forge-* crate, and nothing here reads the launch directory (hard rule 14). |
| `forge-tools`        | One module per integration: the Gotify and Slack connectors, the cron scheduler's family, the outbound Vaultwarden client, and the vault family's own session, fourteen tools (thirteen single tools plus `vault__batch`) and parked calls. Every vault operation requires one approval (a batch `get` whose reveal destination moved under its card takes one additional confirmation card, and a partly cached single `vault__get` whose cached fields lose their approval while its card waits re-parks a fresh full-field card and takes that approval; a declined or sent-back call is refused rather than approved), and an identical repeat read by the same seat while the vault session is unlocked reuses that approval with no card and no ask frame, audited `cached`; an all-cached read-only batch runs with no card, audited `cached` per row; writes are never cached; every valid write call parks a card. The settings and documents host-native tool families live here too, each a `HostToolProvider` over a facade trait whose host side the workspace keeps in its `mcp_host` module. The `native` module carries two seams: `native::host` is the host-native tool seam (`HostTool`, `HostToolProvider`, `HostToolSpec`) every forge tool family implements, and the remaining modules are the seam for the tools the engine runs in-process: LSP, WebFetch, WebSearch, Monitor, TaskStop, Skill, EnterWorktree, ExitWorktree and the file tools (Read, Write, Edit, NotebookEdit, Glob and Grep) moved out of the claude-headless port behind the `FileHost`, `FileState`, `LspHost`, `WebHost`, `MonitorHost`, `TaskStopHost`, `SkillHost` and `WorktreeHost` host ports. The small tools `native::report_findings` (ReportFindings), `native::repair` (the streamed tool-input repair behind `RepairHost`), `native::result_persist` (the result persistence behind `ResultPersistHost`) and `native::messaging` (SendMessage and ListAgents behind `MessagingHost`) are exposed in the same module for the claude-headless port, along with `native::registry` (the built-in tool definitions data, the name tables and the `--tools` grammar); the port has not adopted them yet. `native::bash` carries the Bash gate's pure command-analysis modules (the parser, the AST classifier, the removal guard and the permission analyzer) that the claude-headless port's Bash gate calls directly, with the parser, AST classifier and removal guard host-free and only the path-gate answers arriving through `BashPermissionsHost`, the Bash tool body behind `BashHost`, and the bash edit-diff engine behind `BashEditDiffHost` (its `reference_read_only_command` helpers exposed for the port's analyzer), with the port's sandbox, shell-task registry, and the Bash child's process spawn and child environment staying in the claude-headless port; the port keeps tool advertisement and order, the schema coercions, the permission gate and its ask frames, and the hooks. Depends on forge-primitives and forge-skills; Gotify's workspace state and message dispatch arrive through the host port forge-workspace implements. The Slack family's clients, subscriptions, durable records, pumps, held drafts, facade and fifteen tools live here behind `SlackStore`, `SlackEmit`, the shared `AskSink` and `SlackFacadeHost`, which the workspace implements. The cron family's schedule set, mutation policy, fire pass and three tools live here behind `CronStore`, `CronEmit`, `CronHost` and `CronFacadeHost` (its durable rows live in `forge-store`), which the workspace implements. The vault family owns its tool descriptions, its ask registry and the policy behind answering one; the workspace keeps the machine-wide `[vault]` session and the registry handle, implements `VaultHost` and `VaultEmit`, and registers the family's `HostToolProvider` and `AskSource`. |
| `forge-sdk`          | The agent subprocess: the certified `claude-headless` port, or the `claude` CLI when the `cli` engine is named. Stream-json codec, transport, control dispatch, the host-native tool transport (`host_tools::HostToolProvider` and `Options::host_tools`: the catalogue is declared in the initialize control request's `hostTools` field and answered over `host_tool_call`), and the options builder. The SDK carries no MCP server of its own; external MCP servers ride `--mcp-config`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `forge-env`          | Live environment probes: the git diff scanner and state reader, the config watch, the file index, the process tree, timezone, token usage and pricing, worktrees, and the TLS trust a probe inherits (`NODE_EXTRA_CA_CERTS` / `SSL_CERT_FILE`, matching the reference CLI). Depends on primitives. Distinct from `forge-paths`: a path helper joins what a config dir already names, while this crate runs the commands and walks the machine. |
| `forge-userdata`     | On-disk Claude user data: the sessions catalog and its mutations, settings documents, memory files, and the transcript replay synthesizer. Depends on primitives and sdk. |
| `forge-agent`        | Drives one SDK client behind a channel-based `Agent` and `AgentHandle`. Owns cloud calls, event translation and tooling; the environment and on-disk user-data halves live in `forge-env` and `forge-userdata`. Async, may shell out. Its auto-approve predicate matches the declared host-tool names exactly, and its prompts speak of forge's native host tools.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `forge-store`        | The durable redb store: one database per config dir at `<app-support>/stores/<hash-of-config-dir>.redb`, with one module per table-owning feature (including sessions, tasks, reviews, handoffs, cron and cron-name pairing, Slack, Gotify, biometric enrolments, account-usage cache, token usage, pricing, policy notes, board-seen stamps, session-tag scans, task history, chases and archive, and the installed dictation and speaking models) and the store migrations (retired-table drops, the seat-label rewrite to `orchestrator`, the engine-spelling boot pass, the one-time seat-state seed to `idle`, and the `in_turn`-to-`working` seat-state rewrite). Depends on primitives, paths, agent, env, userdata and dictate (table rows carry the upstream types). |
| `forge-workspace`    | The multi-session orchestrator and the server's single point of contact. Owns `forge.toml` loading, `DomainSession`, per-session actors, the per-session host-native tool catalogue (`build_forge_catalogue`: 102 tools for a thread, 109 for an orchestrator, declared alphabetically; the orchestrator-only verbs are `agents__spawn`, `agents__despawn`, `agents__update`, `agents__capacity` and `tasks__approve`, `tasks__raise`, `tasks__policy`), declared to the engine in the initialize control request's `hostTools` field and answered over `host_tool_call`, the output-tail reader a call's own read answers from, and the peer envelope parser a view reads delivery prose through. The browser family's tools live in `forge-browser`; this crate implements their facade over the fleet through the `BrowserHost` port it defines. The durable store lives in `forge-store` and is re-exported as `store`.                                                                                                                                                                                                                                                                                                                                                                                   |
| `forge-browser`      | The server's browser. One CEF host process per org profile, shipped as its own signed `Forge Browser.app` so the server never links CEF; the host owns that profile's tabs and paints each one into a WebP stream on the profile's own local socket, multiplexed by tab; a vendored Playwright driver per session holding a tab, each scoped to that tab's page, speaking MCP to the server and CDP to the host's DevTools endpoint; the org profile store under `profiles/<org>/<name>` and its one-time legacy-tree deletion; the idle release; and the service that keeps each session's current tab and answers the tool surface and every viewer call. Its `tools` module is the browser host-native tool family - the 32-spec Playwright surface and the facade trait the workspace implements over the fleet. Depends on primitives, paths, supervise and tools, and nothing above it knows CEF exists. |
| `forge-server`       | The server: what a client reads of the core, and no view of its own. The read surface a client uses, the session records as a view sees them, the transcript fold that says where a conversation's turns sit and the task endings it carries, the sub-agent instance list the session task's own fold keeps and pushes, the call-output read the socket answers from its held conversation (with the workspace's tail reader re-exported for views), and the socket that carries all of it. It also ships the `forge` binary - the whole core booted through the one boot function (`forge_server::boot`). Nothing here draws, so another client attaches beside the one that exists rather than duplicating it. The name is this crate; an external MCP server a session configures is unrelated to it. |
| `forge-test-harness` | The wire-conformance harness for the session socket's recorded contract and the opt-in engine parity matrix. Dev tooling, not in the runtime path.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `forge-dictate-bench` | The dev-only model-exploration tooling the monthly `model-portfolio-review` skill runs: live-role resolution, the STT exploration sweep (the feed's candidates, the download budget, the load smoke and the three comparison questions), the speaking-loop bench (the Kokoro ONNX variants the engine loads, scored over the bundled public corpus), and the fixture-corpus bench that writes the committed trend file. Dev-only: nothing in the runtime path depends on it, `just bench`, the `dictate-sweep*` and `voice-sweep*` recipes run it; its tested-state and results files live under the bench cache, and it reads the workspace's gated `testing` surface rather than owning a forge store. |

The client lives in `client/`, its own workspace root, out of process
entirely: a Svelte page (`client/src/`) that holds the socket on every
client, draws off it and reaches the core only through it. Its shared core
is TypeScript - connection, stores, folds, browser canvas, terminal view,
composer - with a no-defaults `Platform` seam for the capabilities that
differ by client (`client/src/platform/index.ts`: `platform/web.ts` in a
browser, `platform/tauri.ts` in the Tauri host). **The seam's 32 members -
including `shellBrowserChords()` and a `setBrowserKeyboard()` returning a
Promise - are all required and both clients implement each explicitly; there
is no base implementation and no default method**, and a source sweep
(`client/src/platform-boundary.test.ts`) forbids `@tauri-apps`,
`__TAURI_INTERNALS__`, `isTauri` and `canHost(` in non-test `.ts` and
`.svelte` sources under `client/src/` outside `client/src/platform/` (test
files are skipped). The thin Tauri shell under `client/src-tauri/` is the OS
host: it carries the native picker and save dialog, notifications, share
intake, microphone capture, clipboard, biometrics, updates and the perf sink,
and on macOS the local key monitor for the browser takeover's chords; it
holds none of the socket, the records or the browser viewer and canvas.

## Where new code goes

Work top-down; the first match wins, except that item 19 (the durable
store) decides a durable redb table, its store row type and store
migrations ahead of the domain items below.

1. **Audio, speech recognition, or turning either into text** (model
   fetch, transcription, transcript normalization) goes in
   `forge-dictate`. It leans on the capture leaf for the sample rate and
   on `forge-primitives` for the seat its host trait crosses on, and on
   nothing else of the workspace, and its own types stay there even once
   another crate reads them. **The microphone itself** - opening a
   device, negotiating its config, downmixing and resampling, handing
   out frames - goes in `forge-capture`, a leaf a client's own shell can
   depend on without carrying dictation's models. **Text turned into
   speech** (the engine, its model files, the sentence split, the
   utterance bound) goes in `forge-tts`, a leaf beside `forge-dictate`:
   the two directions have disjoint model families and dependencies, and a
   leaf holding both would be one crate with two unrelated engines.
2. **System One decision-model I/O or its host-native tool family** (the
   `[systemone]` config shape, the wire question and answer types with
   their validation, the HTTP call, the `systemone__*` tools and their
   facade) goes in `forge-system-one`; the family and its production facade
   sit in its `tools` module. A leaf but for `forge-tools`, whose
   host-native tool seam the family crosses on, and its own types stay
   there even once another crate reads them.
3. **A terminal's PTY, screen model, command marks, repaint or its
   host-native tool family** (the read loop, the OSC 133 scanner and the
   shell scripts, the text extractor, the state classifier, the
   `terminal__*` tools and their facade) goes in `forge-terminal`; the
   family sits in its `tools` module. A leaf but for `forge-primitives` and
   `forge-tools`, and the only seat fact it carries is the caller's slot;
   beyond that it knows nothing about a socket or a session.
4. **A type that crosses a crate boundary** (an envelope, a snapshot
   struct, a hook payload, anything sent over a channel or touched by
   more than one crate) goes in `forge-primitives`. Data shapes only. A
   store table's own row type is the exception: it lives beside its table
   module in `forge-store` (item 19).
5. **Provider credential resolution, the usage probe, payload-to-snapshot
   mapping** goes in `forge-gateway`,
   as one backend per provider token. **Account selection, account
   health, probe scheduling or backoff** goes there as well: the gateway
   owns the account pool, and the workspace drives it. A probe failure's
   disposition (retry or re-mint) stays in the workspace's account
   loader.
6. **I/O for an integration, inbound or outbound** (its stream client,
   REST lookups, subscription matching, a provider's client and crypto),
   **or the cron scheduler's policy and fire pass**, goes in
   `forge-tools`, one module per integration (its durable schedules live
   in `forge-store`). The family owns its own
   state, its host-native tools and its held asks - Gotify is the exception:
   its tools and in-memory subscription state still live in the workspace (the
   durable subscription rows live in `forge-store`), while what it
   needs from the workspace arrives through host ports (Gotify's
   `GotifyHost`, the vault family's `VaultHost` and `VaultEmit`, the
   Slack family's `SlackStore`,
   `SlackEmit` and `SlackFacadeHost`, the cron family's `CronStore`,
   `CronEmit`, `CronHost` and `CronFacadeHost`). Its tools implement
   `forge-tools`'s host-native tool seam (`native::host::HostTool` /
   `HostToolProvider`),
   so the family never depends on forge-sdk. A native tool moved out of the
   claude-headless port (LSP, WebFetch, WebSearch, Monitor, TaskStop, Skill,
   EnterWorktree, ExitWorktree and the file tools: Read, Write, Edit,
   NotebookEdit, Glob and Grep today) goes in `forge-tools`'s `native` module
   behind a host port the claude-headless port implements, separate from the
   host-native tool seam the forge families declare through. The small tools
   and registry also live in `native`: `report_findings` (the ReportFindings
   body), `repair` (the streamed tool-input repair behind `RepairHost`),
   `result_persist` (the result persistence behind `ResultPersistHost`),
   `messaging` (SendMessage and ListAgents behind `MessagingHost`) and
   `registry` (the built-in tool definitions data, the name tables and the
   `--tools` grammar), exposed for the claude-headless port and not yet
   adopted by it. The Bash gate's command-analysis modules (the parser, the
   AST classifier, the removal guard and the permission analyzer today) and
   the Bash tool body also live in `native`: the parser, AST classifier and
   removal guard are host-free and called directly by the claude-headless
   port, the path-gate answers arrive through `BashPermissionsHost`, and the
   tool body runs behind `BashHost`. The bash edit-diff engine
   (`bashEditDiff`) also lives in `native::bash`: the enablement gates and
   the shadow-repository snapshot sit behind `BashEditDiffHost`, with its
   `reference_read_only_command` helpers exposed for the claude-headless
   port's analyzer and the settings read, temp root and child git resolution
   staying in the claude-headless port. The permission gate, sandbox,
   shell-task registry, the Bash child's process spawn and child
   environment, and hooks stay in the claude-headless port. The
   settings and documents families sit here on the same
   terms: the tool text and the facade trait with its mock live in
   `forge-tools`, and only the host side that reads forge's own state
   stays in the workspace's `mcp_host` module. The browser, terminal and
   systemone families live in their owning crates' `tools` modules
   instead; review and voice stay host-side until their crates land.
7. **Anything that speaks stream-json to the subprocess** (a decoder, a
   new control-request subtype, transport, the host-native tool transport,
   the options builder) goes in `forge-sdk`; the CLI wire is tested by
   forge-sdk's decode tests and the private port repository's differential
   probes.
8. **Live state about the user's environment** (git watching,
   environment probes, settings I/O)
   goes in `forge-env` for machine-local reads (`git_diff`, `worktree`,
   `processes`, `file_index`, `token_usage`, the TLS trust a probe
   inherits) and `forge-userdata` for `~/.claude*` files (`catalog`,
   `settings`, `memory`, `transcripts`). `forge-env`'s
   `token_usage` measures that same transcript tree from the reading side
   rather than owning the records. OAuth and Anthropic API talk stay in
   `forge-agent::cloud`.
9. **The browser the sessions drive** (a host process, the driver, a tab, a
   frame, an org profile, the idle clock, or its host-native tool family -
   the Playwright tool surface and the facade over the fleet) goes in
   `forge-browser`,
   which the server owns as a fleet and the workspace reaches through the
   `BrowserHost` port; the family sits in its `tools` module. A frame's
   wire shape is a `forge-primitives` type; a viewer's drawing is the
   client's.
10. **Orchestration across projects, sessions, accounts, `forge.toml`
    or the command bus** goes in `forge-workspace`. A read a VIEW needs
    is a verb on the view surface below, not a bare method.
11. **A session record as a view sees it, or a decision any view would
    make over one** (the render-ready record, the reducer that derives
    it, the transcript fold that says where a conversation's turns sit)
    goes in `forge-server`. The
    test is "does this render?" - if it does, it is the view's.
12. **A widget, screen, layout or per-view presentation state** goes in
    the client: draw it in `client/src/`. The page holds the single socket
    on every client (`client/src/socket.ts`), so anything that reads or
    writes the core stays in the page; anything that needs the OS crosses
    the no-defaults `Platform` seam (`client/src/platform/`) to the thin
    Tauri host's commands and events. A further Rust view is a crate of its
    own, built against the socket in `forge-server` rather than against the
    core, and a read of the core goes through the view surface in
    `forge-server`, never through `forge-workspace`.
13. **The session socket's recorded contract or the engine parity matrix**
    goes in `forge-test-harness`.
14. **An integration's host-native tool family** (its tools, input schemas
    and the facade trait, with its production implementation where the crate
    can hold it) lives with the crate that owns the integration - that
    crate's own `tools` module, or `forge-tools` where no owning crate
    exists. Gotify is the exception item 6 names: its tools stay in the
    workspace with its in-memory subscription state (the durable subscription
    rows live in `forge-store`). The seam (`forge-tools`'s
    `native::host::HostToolProvider` and `HostTool`) is what a
    family-carrying leaf is allowed to depend on beyond primitives. Review
    and voice stay in the workspace until their own crates land. A family
    implements the host-native tool seam, never built against forge-sdk.
    **External MCP client I/O** - the transports, config load, status and
    policies, pagination, `tools/call`, staged control calls, URL
    elicitation over the `-32042` JSON-RPC error, resources, the MCP skills
    extension, the MCP image pipeline and redaction, the ToolSearch schema,
    matcher and empty-result guidance and the five MCP glue tools - lives
    in `forge-mcp`, behind the `host` seam a caller will implement (no
    caller exists yet: no workspace crate depends on it and the
    claude-headless port has not switched). The crate depends on
    `forge-primitives` and no other forge-* crate, and no workspace crate
    depends on it yet; the `claude-headless` port has not switched to it,
    and its own `src/mcp.rs` still carries its client until the port adopts
    it, replacing its `src/mcp.rs` with a facade over `forge-mcp`. forge's
    own families are host-native tools rather than an MCP server and do not
    depend on it.
15. **Supervision of a long-lived background task** (its restart policy,
    its stop, the snapshot of what is running) goes in `forge-supervise`.
    A leaf: it depends on no forge-* crate, and a member's own loop stays
    in the crate that owns it.
16. **A shipped asset, the table that names one, or the skill runtime
    machinery** (a skill, an agent definition, the wizard's template, the
    review loop, the orchestrator charter, or the catalogue, prompt
    derivation, materialisation, listing, command rows and overrides the
    claude-headless port consumes) goes in `forge-skills`. A leaf with
    serde_json as its only dependency: it depends on no forge-* crate, and
    the agent installer, the install paths, the byte comparison and the
    skill sweep stay in `forge-workspace`.
17. **A machine-local path helper** (forge's app-support base, a
    config-dir digest, the CLI's `projects/` join) goes in `forge-paths`.
    A leaf: it depends on no forge-* crate, and nothing there may read the
    launch directory (hard rule 14). A crate that needs no other sdk
    surface depends on this rather than on `forge-sdk`.
18. **Dev-only model-exploration tooling** (the STT exploration sweep, the
    speaking-loop bench, the fixture-corpus drift bench, and the live-role
    resolution they share) goes in `forge-dictate-bench`, a dev-only crate
    nothing runtime depends on; the monthly `model-portfolio-review` skill
    runs it.
19. **A durable redb table, its row shape, or a store migration** goes in
    `forge-store`. One database per config dir; a table-owning feature's
    module (`sessions.rs`, `state.rs`, `slack.rs`) sits in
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
`subscribe_client()`, and acts through `dispatch()`, which is a verb rather than
an accessor so a view is handed the commands it needs and not the whole
core. All of them exist in `forge-server`, and the client reads
its project roster and agent rows, the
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

Splits across several crates are normal; a git-diff feature naturally
touches env, workspace and server. The rule of thumb is that logic, I/O
and subprocess work a probe needs belong in `forge-env`, on-disk Claude
records in `forge-userdata`, cloud calls, event translation and tooling
in `forge-agent`, cross-crate shapes in primitives, multi-session state
in workspace, a session record as a view sees it in `forge-server`, and
anything a person sees in the client. When in doubt between a shallow
crate and a deeper one, push it down.

Five patterns get caught in review repeatedly:

- **Work in a view that belongs behind the port.** A page draws; anything
  needing the OS goes behind the no-defaults `Platform` seam
  (`client/src/platform/`) and the thin Tauri host's native picker and save
  dialog, notifications, share intake, microphone capture, clipboard,
  biometrics, updates and perf sink, and on macOS the local key monitor for
  the browser takeover's chords. The socket is the page's own
  (`client/src/socket.ts`) on every client and is not routed through the
  host or the browser host. In Rust, a probe or scan a view asks for spawns
  its subprocess in `forge-env` and is exposed as a workspace method; the
  subprocess that IS the agent belongs to `forge-sdk`.
- **Adding a `SessionUpdate` variant for data that never leaves one
  view.** If both producer and consumer are the same view, use a
  separate channel.
- **Defining the same shape in two crates.** Lift it to primitives, or
  import the re-export.
- **Provider dispatch outside `forge-gateway`.** A match on
  `Provider` in workspace or a view is the thing `forge-gateway` exists
  to delete.
- **Reaching around the command bus for a user action.** User-initiated
  actions go through `dispatch`; query-style refreshes are direct
  methods.

## The server stack and the client stack

Two stacks, and one test decides which side a thing is on: **does removing
it change what the data IS, or only how it is DRAWN?** Only drawn means it
belongs to the client.

- **The server stack** is `forge-server` and everything under it: what a
  client reads of the core, the records as a view sees them, the folds, the
  working tree as state, and the socket that carries it. It is what a client
  cannot work out for itself, and it is the same for every client.
- **The client stack** is whatever draws: the Svelte page in `client/`
  today, whatever lands
  beside it after. Glyphs, colours, weights, spacing, an order chosen for
  display, the label a row is spelled with, the stripping of a command's
  escape sequences - any choice about appearance rather than a fact about
  the session.

Three things hold at the line:

- **The client relies on the server completely, and `forge.toml` stays the
  single source of truth.** So the server MAY hold a catalogue, a set, an
  index or a setting that a client reads - that is the server doing its job.
  What it may NOT hold is the decision about how any of it appears.
- **The server owns no git-level presentation.** It carries the working tree
  as state - the branch, what changed, and the changed files' raw hunks -
  and nothing that renders any of it: no colouring, no tree, no folding, no
  highlighted excerpt. A hunk crosses as lines with their kinds and line
  numbers, which is what changed; how any of it appears is the client's.
- **A presentation the client needs moves into the client; it is never
  dropped.** A thing both need keeps its home on the server with only the
  presentation half leaving, so the server stays the full statement of
  what the data is.

## The view contract

One entry point in each direction, and the workspace's stream fans out
to however many views subscribe.

```
the client  --  Workspace::dispatch(Command)          ->  forge-workspace
the client  <-  SessionUpdate via subscribe_mirror()  --  forge-workspace
                / subscribe_answerer()
```

`subscribe_mirror()` and `subscribe_answerer()` hand every caller a stream of
its own, so a second view attaches beside the one that exists rather than
being refused the one receiver. A stream carries what the workspace emits
after that call and nothing before it, so a view that attaches late reads
what it missed from the subject's snapshot; a view that drops its
subscription leaves the fan-out. The old `Workspace::subscribe()` - the first
caller took a pre-attach backlog - had no production caller and is gone. The
socket's own fold takes the mirror at boot, before any session spawns, and
each client takes `subscribe_client()` through the surface with the role it
declared.

A subscriber declares whether it can answer the workspace's prompts.
Every prompt reaches both roles, and a permission, question or tool ask
parks for the person whoever is attached - a client that connects later
reads it from the seat's `pending_asks`. The role decides only the browser
and terminal hand-offs, which fail closed when no answerer is attached
rather than park a tab or a keyboard nobody can take.

That is the whole contract. There are no callback hooks, and no state shared
between a view and the core. Query-style refreshes such
as context usage and the MCP snapshot are plain
`Workspace` methods rather than command variants, because they are
reads rather than user actions.

**Both enums address a session by its slot.** A slot is the
`(org, project, label)` triple `forge-primitives`' `SessionSlot`
carries: it names the seat, and the claude session id names the
occupant. The project's own agent is the reserved label `orchestrator`;
every other label in the project is a thread. `/new` and `/resume` swap
the occupant and leave the slot alone, so a `Command` carries a slot and
a `SessionUpdate` routes on
one; nothing infers a bucket from a wire session id. A session id
survives only where the `claude` CLI or the child's own address needs
it: the `--session-id` / `--resume` arguments, the gateway binding's
URL segment, the stream-json `session_id` field, and the transcript
filenames with the caches that mirror them. `SessionUpdate::Connected`
and `SessionReplaced` also carry one, since they announce a new
occupant: the id is their payload, the slot is still their address.

`DomainSession`, on the workspace side, keeps only workspace-internal
routing metadata, plus the pending-interaction and turn-state
bookkeeping the session actors need; the operational state a view
renders lives on the session record `forge-server` derives for it.

One thing about this boundary surprises people: **`forge-workspace` is a
thin facade, not strong isolation.** The boundary is enforced by the
dependency graph (the client is out of process entirely), not by
visibility: workspace re-exports the `forge-agent`, `forge-env` and
`forge-userdata` submodules the server reads, so the server sees those
crates' surfaces under the workspace's name. Do not read an isolation
guarantee into it.

## The host-native tool families

forge's own tools are host-native tools: the workspace declares one
catalogue to the engine in the initialize control request's `hostTools`
field and answers each call over a `host_tool_call` control request. The
seam is forge's own extension of the engine wire, declared only to the
built-in engine (`engine = "forge"`); the `claude` CLI, when named as the
engine, is given no host tools. That CLI-engine path is transitional: it
is supported today and goes once the `claude-headless` port ships as part
of forge (no separate engine binary to install), leaving every session on
the built-in engine. A tool's name is bare
- `agents__whoami`, `tasks__update`, `browser_navigate`,
`systemone__ask_choice`, `voice__say` - with no `mcp__forge__` prefix; a
transcript recorded before forge's tools became bare names still carries
the legacy `mcp__forge__<group>__<tool>` spelling, which the client
resolves to the same family and draws the same way. `browser` is the
exception there too: before forge's tools became bare names its names took
the single-underscore form `mcp__forge__browser_navigate`. There are
thirteen families today: `agents`, `browser`, `documents`, `review`, `cron`,
`tasks`, `gotify`, `slack`, `settings`, `systemone`, `terminal`, `voice`
and `vault`. Every host tool is deferred behind ToolSearch: ToolSearch is
the engine's tool that fetches a deferred tool's definition on demand,
"deferred" means the tool is declared in the catalogue but withheld from
the session's tools array until ToolSearch fetches it, and "zero eager"
means no host tool is placed in the session's tools array at session
start - the engine's own built-ins are the only eager entries, and every
forge host tool arrives through ToolSearch when fetched.

`browser` is the exception to the name pattern: its tools are upstream
`@playwright/mcp`'s own names - `browser_navigate`, not `browser__navigate` -
which is what keeps a prompt written against a Playwright MCP server
resolving here unchanged. Every other family renders as `<family>__<verb>`,
the document hand-off included: `documents__hand_off`.

Every family is declared for every session on the built-in engine; no
family is gated by configuration. `systemone`, `voice` and `vault` stay
declared when `[systemone]` or `[tts]` is off or `[vault]` is absent, and
the tool itself answers the not-configured refusal at call time. The
catalogue is fixed for both session kinds, sorted alphabetically: 102
tools for a thread and 109 for an orchestrator.
Every `vault__*` call requires one approval - the thirteen single
tools one card each, and `vault__batch` one card for up to 50 actions in the
agent's order. An identical repeat read by the same seat while the shared
session stays unlocked reuses its approval: it runs live against Vaultwarden
with no card, no ask frame and no pending bump (the seat's
`pending_request_seq` counter does not move), audited `cached`; an all-cached
read-only `vault__batch` runs with no card and audits its rows `cached`. Two
paths take one more approval: a batch `get` whose reveal destination moved
under its card takes an additional confirmation card, and a partly cached
single `vault__get` whose cached fields lose their approval while its card
waits re-parks a fresh full-field card and takes that approval. A declined or
sent-back call is refused rather than approved. Writes are never cached; every
valid write call parks a card;
a vault lock, a `[vault]` reload that rebuilds the
session and a process restart clear the whole cache; a despawn, a close, a
cascade and a failed transition that releases the slot always clear that
seat's entries. A spawn or heal attempt that fails before the seat connects
also clears them, unless a live replacement already owns the slot (a new
session already spawned for that seat and not yet released); a failed task
records the failure on the seat before it releases the slot - when it exits
before connecting, or in Drop before answering its teardown - so a racing
spawn that registers first still clears at registration. A spawn refused
before it is admitted - its label already live, its previous despawn still
cleaning up, the project's thread cap reached, or its worktree already claimed
or shared with another project - leaves them alone; admission completes once
those four checks pass. An admitted spawn refused or failed before connecting
clears them, including a later refusal when git cannot create the thread's
worktree (the worktree-obstacle refusal). A fresh spawn (a new occupant
rather than a resume) for the same label after a crash clears the seat's
entries as it starts, before the new occupant can be seen on the seat, so
even a crashed occupant that still owns the slot cannot pass its approvals on.
`/new` and `/resume` on a live seat keep them, as do a connected occupant's
crash exit while a heal is pending and the heal's resume spawn; a `/new` on a
seat with no running session (including a handoff's fresh start naming its
successor id, a new thread conversation a handoff starts under that explicit
id rather than a resume of the stored one) is a fresh spawn and clears them,
while a `/resume` on a seat with no running session keeps them. A death forge
will not heal (healing off, a seat that cannot be healed such as an ad-hoc
seat with no stored row of its own, or during shutdown, attempts used up, or
the seat's project no longer configured) clears them only while the dying task
still owns the slot (a stale death from a superseded task clears nothing, and
a stopped seat's death - a seat deliberately stopped by a close or despawn -
clears nothing), so a stale death cannot clear a live successor's own cached
approvals; what stops a replacement occupant inheriting them is the
fresh-spawn registration clear above. The shared
session asks for the master password in the dock's masked field on the
first call after a start.

External MCP servers ride the engine's own MCP config (`--mcp-config`) and
appear under the session's `mcp` read. The external MCP client - its
transports, config load and status rows, pagination, `tools/call`, staged
control calls, URL elicitation over the `-32042` JSON-RPC error, resources,
the MCP skills extension, the image pipeline and redaction, the ToolSearch
schema, matcher and empty-result guidance, and the five MCP glue tools
(`ListMcpResourcesTool`, `ReadMcpResourceTool`,
`ReadMcpResourceDirTool`, `RefreshMcpTools`, `WaitForMcpServers`) - lives
in `forge-mcp`, behind the `host` seam a caller will implement (no caller
exists yet: no workspace crate depends on it and the claude-headless port
has not switched). External servers only: the crate carries no in-process
SDK-server transport and no JavaScript-formatting JSON layer. It depends
on `forge-primitives` and no other forge crate, and no workspace crate
depends on it yet. The `claude-headless` port has not switched to it: its
own `src/mcp.rs` still carries its client until the port adopts it,
replacing its `src/mcp.rs` with a facade over `forge-mcp`.

A family's tools live with the crate that owns them: the vault, Slack and
cron families and `settings` and `documents` are described in
`forge-tools`; `browser`, `terminal` and `systemone` live in the crate that
drives them (`forge-browser`, `forge-terminal`, `forge-system-one`, each in
its `tools` module); `agents`, `tasks` and `gotify`, and the `review` and
`voice` families, stay host-side with the workspace until their own crates
land. Every family implements `forge-tools`'s host-native tool seam
(`native::host::HostTool` / `HostToolProvider`), which the workspace composes in
`build_forge_catalogue`; for browser, terminal, settings and documents the
workspace keeps the host side in `mcp_host`; systemone's production facade
lives in `forge-system-one` itself, and the vault, Slack and cron host sides
stay in the workspace's own modules. The native tools moved from the
claude-headless port (LSP, WebFetch, WebSearch, Monitor, TaskStop, Skill,
EnterWorktree, ExitWorktree and the file tools Read, Write, Edit,
NotebookEdit, Glob and Grep) live in `forge-tools`'s `native` module and are
a separate seam from the host-native tool families: the claude-headless
port keeps their advertisement and ordering, the schema coercions, the
permission gate and its ask frames, and the hooks. The small tools and
registry also live there, exposed for the claude-headless port and not yet
adopted by it: `native::report_findings` (ReportFindings), `native::repair`
(the streamed tool-input repair behind `RepairHost`),
`native::result_persist` (the result persistence behind `ResultPersistHost`),
`native::messaging` (SendMessage and ListAgents behind `MessagingHost`) and
`native::registry` (the built-in tool definitions data, the name tables and
the `--tools` grammar). The Bash gate's command-analysis modules (the
parser, the AST classifier, the removal guard and the permission analyzer)
and the Bash tool body also live in `native`: the parser, AST classifier and
removal guard are host-free and called directly by the claude-headless port,
the path-gate answers arrive through `BashPermissionsHost`, and the tool
body runs behind `BashHost` and the bash edit-diff engine runs behind
`BashEditDiffHost` (its `reference_read_only_command` helpers exposed for
the claude-headless port's analyzer), with the port's sandbox, shell-task
registry, and the Bash child's process spawn and child environment staying
in the claude-headless port.

Two groups vary by session kind: inside `agents`, any session may `list`,
`send_message`, `whoami` and `handoff`, while the four verbs that act on
the caller's own project - `spawn`, `despawn`, `update` and `capacity` -
are orchestrator-only; and inside `tasks`, `tasks__approve` (it attests a
look the user already gave), `tasks__raise` (it re-raises a row waiting on
the user so the person's wait notification fires again) and `tasks__policy`
(it reads and writes the project's policy notes) are the orchestrator's own
doors and are not offered to a thread, while `tasks__answer` (it records the
user's answer, the value their ask kind needs) is offered to both: the
orchestrator records any ask in its project, and a thread records the answer
to an ask on a row it holds. A thread cannot mint a user ask; the
orchestrator may put one (`tasks__wait` `kind: user`) on any owned row in
its project, a thread's own row included, and the row stays its owner's. One
tool does too: `browser_end_host` is an orchestrator's own door, listed for
both session kinds and refused to a thread, because it ends a browser host
every session on the profile shares. Reach is the same for both: a target is a
slot, `(org, project, label)`, so a thread addresses another project's agent
as directly as its own orchestrator.

## Single instance per config directory

One forge process owns one config directory and runs many sessions
inside it. When the guard is in force, a second instance is refused at
boot, naming the holder's PID when it can read one from the lockfile.

The guard is best-effort rather than absolute. If the application-support
directory will not resolve, the `locks/` directory cannot be created,
the lockfile will not open, or `flock` fails for any reason other than
the contended one, forge logs a warning and boots without the
guarantee.

The lock is a non-blocking exclusive `flock` on a dedicated file. The
holder truncates and rewrites its PID into that same file through the
locked descriptor, which is safe; what must never happen is the file
being _replaced_, because `flock` binds to the inode rather than the
path. That is why it lives under forge's machine-local
application-support directory at `locks/<hash>.lock` and not in the
config directory: a sync tool that replaces the file
by rename would swap the lock out from under a running process on
another machine.

## The UI surface pages

The [client's pages](./ui/client/index.md) live under `ui/client/` and
are the visual reference for every surface the client can currently
draw, with the drawing each surface is held against beside it; the
mark-provenance sheets stay in `docs/mockups/`. They are
scoped to current state only, and a surface's page lands in the same
change as the surface.

## The client's standard

The client under `client/` is a Svelte app that connects to a running
forge and draws it. It is gated like the Rust side rather than beside
it: `just check` runs the client web steps (Prettier, ESLint on
typescript-eslint's type-checked configs, `svelte-check`, `tsc --noEmit`
and then vitest) and the shell crate's steps (its rustfmt check
`client-tauri-fmt`, its clippy and tests `client-tauri-clippy` and
`client-tauri-test`, and its android warnings check
`client-android-warnings`: the crate compiled for
`aarch64-linux-android` with warnings denied, which is what catches
desktop-only code going dead on Android) as two of its four independent
groups, so one command decides both stacks and its verdict line names the
first failing step whichever side it is on. The four groups run
concurrently, capped by `FORGE_CHECK_JOBS` (default 4), and
`just check-serial` runs the same steps one at a time.

The shell under `client/src-tauri/` is its own workspace root, so
`just check`'s workspace-side steps never reach it; CI compiles it in the
`client-tauri` job (its clippy and tests), and the `cargo fmt --check`
job's second invocation carries its rustfmt check. Both jobs run when the
shell, `crates/forge-capture`, `clippy.toml`, the root `Cargo.toml` or the
toolchain changes. Every build and
test job in `ci.yml` is path-filtered, and the ruleset requires two
checks: `ci-required`, that workflow's aggregate, which always runs and
fails if a job whose paths changed was skipped, and the docs workflow's
`build site`, which runs on every pull request.
`client-tauri-fmt`, `client-tauri-clippy`, `client-tauri-test`
and `client-android-warnings` are the steps of `just check` that do, and
the shipping build is still outside both gates. The Unicode punctuation
gate, which CI runs too, and the client's Prettier step do.
`just client-tauri-check` builds the shell in the shipping configuration
and `just client-tauri-bundle` adds the bundles, and the first is the one
to run before handing over a change there.

The rules a gate cannot see are the same shape as the ones above. The
denied constructs are `any`, non-null assertion, `@ts-ignore`,
`innerHTML`, `eval` and floating promises, and a waiver carries its
reason the way an `#[allow]` does. The form is not free: a hook in this
repo blocks an inline suppression comment in TypeScript, so a waiver
there is a scoped entry in `client/eslint.config.js` - and fixing the
code so it needs none comes first. `client/tsconfig.json` keeps
`noUncheckedIndexedAccess`, `noImplicitReturns`, `noUnusedLocals`,
`noUnusedParameters` and `exactOptionalPropertyTypes`, because
`noImplicitReturns` being off is what once let a lifecycle fall out of a
match and return `undefined`, which threw at render instead of failing
the build.

An unknown value from the wire is narrowed once, where it enters, under
`client/src/wire/`, so every union downstream stays exhaustive and a
variant the server adds is a compile error rather than a render crash.
Every state a page can be in - loading, empty, failed, unknown - has a
rendering, and a page that draws a healthy state for an unknown one is
a defect rather than a gap. Accessibility is a rule: semantic markup,
every interactive element reachable by keyboard, no colour as the only
carrier of a state, and axe over the rendered markup as a page test.
The design skills are picked up when the work is something a person will
look at, and before the code is written rather than at review time:
`frontend-design` to originate a look that has no drawing behind it, and
`ui-ux-pro-max` with its family for the quality checklist, the tokens and
the component specs. The order of authority is the mockup, then this
standard, then the skills' generic guidance - a salvaged or approved look
is not re-litigated by a database of styles - and that order holds
whether or not they are installed, since they are user-level plugins
rather than something this repo carries.

**And the shipped app is a shell.** Its only input is the server URL: it
carries no fixture, no mock data and no dev-only default, opens on the
last address a connection was kept on and shows the connect screen when
none does, and never falls back to bundled data. The fixtures live under
`client/src/dev/` and `client/src/dev/fixture.test.ts` builds the app and
fails if one reaches the bundle.
