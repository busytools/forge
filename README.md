# forge

A Rust workspace that drives an engine binary over the `claude` CLI's
stream-json wire: a server that runs multi-session orchestration, the
clients that draw it, plus an SDK that speaks that protocol over stdio.
The engine is the certified `claude-headless` port by default, or the
`claude` CLI when something names it (an org or project `engine` key, a
thread's recorded engine, or a spawn argument - see
[the engine](docs/book/src/configuration.md#the-engine)).

forge never calls the Anthropic API directly. It spawns an engine binary
and talks to it - the certified `claude-headless` port by default, or the
`claude` CLI when something names it - so the engine stays the thing that
runs the agent loop.

**[Documentation](https://busytools.github.io/forge/)** - **[API reference](https://busytools.github.io/forge/rustdoc/)**

## Not a port of the Python SDK

`forge-sdk` and Anthropic's Python `claude-agent-sdk` speak the same wire:
the stream-json contract the `claude` CLI defines and the certified
`claude-headless` port replicates. That is the whole of the relationship:
no shared API shape and no parity target. The reference CLI's stream-json
wire shapes are the baseline, and the certified port replicates them; forge's
host-native tool transport (`hostTools` in the initialize control request,
`host_tool_call` requests answered by the host) is forge's own extension of
that wire, declared only to the built-in engine (`engine = "forge"`), and the
`claude` CLI does not speak it. Byte-for-byte parity with the reference CLI -
the exact JSON spelling and key order its serializer produces - is no longer
required.

## Crates

Strictly acyclic:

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

| Crate | Description |
|---|---|
| [`forge-primitives`](crates/forge-primitives) | Every type that crosses a crate boundary: message envelopes, content blocks, hook and permission payloads, IDs, render-side views. Pure data, plus the ask seam's two stateless trait signatures. |
| [`forge-capture`](crates/forge-capture) | Microphone capture: the input device, the input plan, the downmix and resampler, and the mono model-rate audio a host reads from it. A leaf: depends on no forge-* crate, so a client's own shell captures through it and `forge-dictate` takes its sample rate. |
| [`forge-skills`](crates/forge-skills) | The shipped assets and the skill runtime machinery: the 105 skills (including the handoff, wizard and review-loop skills), the 34 agent definitions, the wizard's template and the orchestrator charter, with the tables that name them, plus the `runtime` module's skill catalogue, prompt derivation, materialisation, listing renderer, command rows and overrides that the claude-headless port consumes (the port pins this crate). Materialisation reads `CLAUDE_CODE_TMPDIR`/the temp dir and the clock, and the repository check runs `git`. It depends on serde_json only and stays a leaf with no forge-* dependency, no installation, no path policy and no persistent state; `forge-workspace` carries the agent installer and the skill sweep. |
| [`forge-dictate`](crates/forge-dictate) | The dictation primitive: audio in, text out. Owns its model files, speech recognition and normalization, and takes audio as mono frames a host pushes in. Its forge-* dependencies are the capture leaf, for the sample rate, and `forge-primitives`, whose types its host trait crosses on; the leaf rule's intent is no workspace or server coupling, not no primitives. It knows nothing about a host. |
| [`forge-tts`](crates/forge-tts) | The speech primitive: text in, audio chunks out. Owns the Kokoro-82M engine (ONNX Runtime in process, with Misaki's G2P), the model files a speaking model is made of, sentence splitting and the utterance bound. A leaf: it depends on no forge-* crate and knows nothing about a host. |
| [`forge-system-one`](crates/forge-system-one) | The System One decision-model client: the `[systemone]` config shape, the wire question/answer types with their validation, and the HTTP call with its timeout and error mapping. Its `tools` module is the systemone host-native tool family. A leaf but for tools. |
| [`forge-terminal`](crates/forge-terminal) | One terminal per seat: the PTY, the screen model and the read loop, the OSC 133 scanner and the shell integration scripts, the text extractor, the attach repaint, and the state classifier. `alacritty_terminal` is its only terminal dependency; the event loop is forge's own, because the client's stream is the raw bytes. Its `tools` module is the terminal host-native tool family. A leaf but for primitives and tools. |
| [`forge-supervise`](crates/forge-supervise) | Supervision for forge's long-lived background tasks: one registry that starts a member's future, restarts a death with bounded backoff, refuses to resurrect a deliberate stop, and answers a snapshot of what is running. A leaf: depends on no forge-* crate. |
| [`forge-gateway`](crates/forge-gateway) | The account pool: one backend per provider token (credential resolution, the usage probe's HTTP and payload mapping), plus account selection by declared models, account health, probe scheduling and backoff. Depends on forge-primitives only. |
| [`forge-mcp`](crates/forge-mcp) | forge's external MCP client: the server config load, normalization, policy, status rows and `McpHost` lifecycle (`config`); the stdio and remote transports - SSE and streamable HTTP - with their schema and stream layers, and the WebSocket client its ws transport uses (`transport`, `websocket`); the `Client` enum over stdio, remote and WebSocket, input-required replay, the call watchdog and cancel, and pagination (`client`, `list`, `call`); the `mcp_call` and `control_read_resource` control path, the tool catalogue surface, `ToolDisplay`, the `headersHelper` runner and the staged `mcp_call` envelope (`control`, `control/staged`); URL elicitation over the `-32042` JSON-RPC error with its context and roots (`elicitation`); the resource handlers and the five MCP glue tool schemas (`ListMcpResourcesTool`, `ReadMcpResourceTool`, `ReadMcpResourceDirTool`, `RefreshMcpTools`, `WaitForMcpServers`) in `resources`; the MCP skills extension (`skills`); the ToolSearch schema, matcher and empty-result guidance (`deferred`); the wire names, server capability checks and tools-changed supervisor (`tools`); status-error redaction (`redact`), the image pipeline (`image`) and the pure helpers (`support`). Everything it cannot work out itself arrives through the `host` seam (`Host`, composed of `SettingsHost`, `ChildEnvHost`, `HttpHost`, `ControlBridgeHost`, `HookHost`, `SessionHost`, `SkillsHost` and `StderrHost`, the host's stderr sink, carrying the reference's raw stderr sentences and the crate's own diagnostics (the settings-load failure, the dropped over-deep JSON payload report and the JSON parser-unavailable report); `McpHost::new(host)`, `McpHost::connect(host, specs, user_agent)`, `McpHost::launch(host, ...)`). External servers only: the crate carries no in-process SDK-server transport and no JavaScript-formatting JSON layer. Depends on `forge-primitives` and no other forge-* crate, and no workspace crate depends on it yet. The `claude-headless` port has not switched to it: its own `src/mcp.rs` still carries its client until the port adopts it, replacing its `src/mcp.rs` with a facade over `forge-mcp`. |
| [`forge-paths`](crates/forge-paths) | The machine-local path helpers: forge's app-support base, the config-dir digests the single-instance lock and the state store key on, and the `projects/` join for a caller that already holds a resolved `config_dir`. A leaf: depends on no forge-* crate, and nothing here reads the launch directory. |
| [`forge-env`](crates/forge-env) | Live environment probes: the git diff scanner and state reader, the config watch, the file index, the process tree, timezone, token usage and pricing, worktrees, and the TLS trust a probe inherits. Depends on primitives. |
| [`forge-userdata`](crates/forge-userdata) | On-disk Claude user data: the sessions catalog and its mutations, settings documents, memory files, and the transcript replay synthesizer. Depends on primitives and sdk. |
| [`forge-tools`](crates/forge-tools) | One module per integration: the Gotify connector, the Slack family's clients, subscriptions, durable records, pumps, held drafts, facade and fifteen tools, the cron scheduler's family - schedule set (durable rows in `forge-store`), fire pass and three tools - the outbound Vaultwarden client, and the vault family's session, fourteen tools (thirteen single tools plus `vault__batch`) and held asks; every vault operation requires one approval, except that a batch `get` whose reveal destination moved under its card takes one additional confirmation card and a partly cached single `vault__get` whose cached fields lose their approval while its card waits re-parks a fresh full-field card and takes that approval; a declined or sent-back call is refused rather than approved. An identical repeat read by the same seat while the vault session is unlocked reuses that approval with no card and no ask frame (audited `cached`); an all-cached read-only batch runs with no card; writes are never cached; every valid write call parks a card. The settings and documents host-native tool families live here too, each a `HostToolProvider` whose host side the workspace keeps. The `native` module carries two seams: `native::host` is the host-native tool seam (`HostTool`, `HostToolProvider`, `HostToolSpec`) every forge tool family implements, and the remaining modules are the seam for the tools the engine runs in-process: LSP, WebFetch, WebSearch, Monitor, TaskStop, Skill, EnterWorktree, ExitWorktree and the file tools (Read, Write, Edit, NotebookEdit, Glob and Grep) moved out of the claude-headless port behind the `FileHost`, `FileState`, `LspHost`, `WebHost`, `MonitorHost`, `TaskStopHost`, `SkillHost` and `WorktreeHost` host ports. The small tools `native::report_findings` (ReportFindings), `native::repair` (the streamed tool-input repair behind `RepairHost`), `native::result_persist` (the result persistence behind `ResultPersistHost`) and `native::messaging` (SendMessage and ListAgents behind `MessagingHost`) are exposed in the same module for the claude-headless port, along with `native::registry` (the built-in tool definitions data, the name tables and the `--tools` grammar); the port has not adopted them yet. `native::bash` carries the Bash gate's pure command-analysis modules (the parser, the AST classifier, the removal guard and the permission analyzer) that the claude-headless port's Bash gate calls directly, with the parser, AST classifier and removal guard host-free and only the path-gate answers arriving through `BashPermissionsHost`, the Bash tool body behind `BashHost`, and the bash edit-diff engine behind `BashEditDiffHost` (its `reference_read_only_command` helpers exposed for the port's analyzer), with the port's sandbox, shell-task registry, and the Bash child's process spawn and child environment staying in the claude-headless port; the port keeps tool advertisement and order, the schema coercions, the permission gate and its ask frames, and the hooks. Depends on forge-primitives and forge-skills. |
| [`forge-sdk`](crates/forge-sdk) | The agent subprocess: the certified `claude-headless` port, or the `claude` CLI when the `cli` engine is named. Stream-json codec, transport, control dispatch, the host-native tool transport (`host_tools::HostToolProvider` and `Options::host_tools`: the catalogue is declared in the initialize control request's `hostTools` field and answered over `host_tool_call`), options builder. The SDK carries no MCP server of its own; external MCP servers ride `--mcp-config`. |
| [`forge-agent`](crates/forge-agent) | Drives one SDK client behind a channel-based `Agent` and `AgentHandle`. Cloud calls, event translation, tooling; the environment and user-data halves live in `forge-env` and `forge-userdata`. Its auto-approve predicate matches the declared host-tool names exactly, and its prompts speak of forge's native host tools. |
| [`forge-store`](crates/forge-store) | The durable redb store: one database per config dir at `<app-support>/stores/<hash-of-config-dir>.redb`, with one module per table-owning feature (including sessions, tasks, reviews, handoffs, cron and cron-name pairing, Slack, Gotify, biometric enrolments, account-usage cache, token usage, pricing, policy notes, board-seen stamps, session-tag scans, task history, chases and archive, and the installed dictation and speaking models) and the store migrations (retired-table drops, the seat-label rewrite to `orchestrator`, the engine-spelling boot pass, the one-time seat-state seed to `idle`, and the `in_turn`-to-`working` seat-state rewrite). Depends on primitives, paths, agent, env, userdata and dictate (table rows carry the upstream types). |
| [`forge-workspace`](crates/forge-workspace) | Multi-session orchestrator and the server's single point of contact. Owns `forge.toml`, per-session actors, the per-session host-native tool catalogue (`build_forge_catalogue`: 102 tools for a thread, 109 for an orchestrator, declared alphabetically; the orchestrator-only verbs are `agents__spawn`, `agents__despawn`, `agents__update`, `agents__capacity` and `tasks__approve`, `tasks__raise`, `tasks__policy`), declared to the engine in the initialize control request's `hostTools` field and answered over `host_tool_call`, the output-tail reader a call's own read answers from, and the peer envelope parser a view reads delivery prose through. Reaches the durable store through `forge-store`, re-exported as `store`. |
| [`forge-browser`](crates/forge-browser) | The server's browser: a CEF host process per org profile (shipped as its own signed `Forge Browser.app`) that owns its profile's tabs, a vendored Playwright driver per session holding a tab (each scoped to that tab's page), WebP frame encoding per tab, the org profile store and its one-time legacy-tree deletion, the idle release, and the service the tool surface and the viewers call. Its `tools` module is the browser host-native tool family - the Playwright tool surface and the facade the workspace implements over the fleet. |
| [`forge-server`](crates/forge-server) | The server: what a client reads of the core, and no view of its own. The read surface a client uses, the session records as a view sees them, the transcript fold that says where a conversation's turns sit and the task endings it carries, the sub-agent instance list the session task's own fold keeps and pushes, the call-output read the socket answers from its held conversation (with the workspace's tail reader re-exported for views), the boot path the `forge` binary runs, and the socket that carries all of it. Sits between the workspace and whatever draws. The name is this crate; an external MCP server a session configures is unrelated to it. This crate ships the `forge` binary. |
| [`forge-test-harness`](crates/forge-test-harness) | Wire-conformance harness for the session socket's recorded contract and the opt-in engine parity matrix. |
| [`forge-dictate-bench`](crates/forge-dictate-bench) | Dev-only model-exploration tooling the monthly `model-portfolio-review` skill runs: live-role resolution, the STT exploration sweep, the speaking-loop bench over the Kokoro ONNX variants, and the fixture-corpus bench that writes the committed trend file. Dev-only: nothing in the runtime path depends on it; `just bench`, the `dictate-sweep*` and `voice-sweep*` recipes run it. |

The client lives in `client/`, its own workspace root: a Svelte page that
holds the socket on every client, inside a thin Tauri shell (`client/src-tauri/`)
as the OS host, with a no-defaults `Platform` seam (`client/src/platform/index.ts`)
between its web and Tauri implementations: the seam's 32 members - including
`shellBrowserChords()` and a `setBrowserKeyboard()` returning a Promise - are
all required and implemented explicitly in both, with no base implementation
and no default method, and a source sweep (`client/src/platform-boundary.test.ts`)
forbids `@tauri-apps`, `__TAURI_INTERNALS__`, `isTauri` and `canHost(` in
non-test `.ts` and `.svelte` sources under `client/src/` outside
`client/src/platform/` (test files are skipped). The Tauri shell carries the
OS capabilities and, on macOS, the local key monitor for the browser
takeover's chords; it holds none of the socket, the records or the browser
viewer and canvas. The client part of
[the book](https://busytools.github.io/forge/) is the visual map of every
surface it can draw.

## Getting started

Requires nightly Rust at the date pinned in `rust-toolchain.toml`
(rustup applies it automatically), the `claude-headless` port binary (the
built-in engine's binary) and the `claude` CLI (the `cli` engine's),
`cargo-nextest`, and a native toolchain for the dictation model runtimes -
a C and C++ compiler, `cmake`, `libclang`, and ALSA headers on Linux. The
[install page](docs/book/src/install.md) has the per-platform packages and
the engine section has the values.

```bash
just check                  # fast checks, Rust, client web and shell, in parallel
just check-feature-configs  # the configuration `just check` leaves out
just install                # build and install the `forge` binary
```

forge reads exactly one configuration file,
`<config_dir>/forge/forge.toml`, and needs it before it will start. The
[configuration reference](https://busytools.github.io/forge/configuration.html)
documents every key and has a complete example.

## One thing to know before running it

forge takes an exclusive lock on a config directory, so a second forge
on the same config directory is normally refused at boot, naming the
holder's PID. The guard is best-effort and warns rather than failing if
it cannot be established.

## Scope

forge was written for one person's use across a few machines.
Development is macOS-first. It is open source because the code may be
useful to read or build on, not because it has been generalised.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## Licence

MIT. See [LICENSE](LICENSE).
