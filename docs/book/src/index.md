# What forge is

forge is a Rust workspace that drives an engine binary over the `claude`
CLI's stream-json wire - the certified `claude-headless` port by default,
or the `claude` CLI when something names it (an org or project `engine`
key, a thread's recorded engine, or a spawn argument; see
[The engine](./configuration.md#the-engine)). It is three things sharing a
repository:

- **A server for many sessions.** One `forge` process holds many agent
  sessions across several projects and several accounts. It
  runs headless and serves one WebSocket, on `127.0.0.1` by default, so
  reaching it
  from another machine is a `[server] bind` line rather than a second
  forge.
- **An SDK for the engine binary.** `forge-sdk` spawns the engine and
  speaks the CLI's stream-json protocol over stdio: the codec, the
  transport, control-request dispatch, and the host-native tool transport
  (`hostTools` declared at initialize, `host_tool_call` answered by the
  host).
- **A client that draws it.** The app under `client/` - a Svelte page
  that holds the socket on every client, with a thin Tauri OS host on
  desktop and Android - connects to the socket and renders everything:
  the fleet, per-session chat, a projects board, the inspector, tasks
  and reviews. A client subscribes to a subject -
  the home, a session, the
  token/cost pool - and is answered with that subject in full and its
  version; from there it hears typed patches carrying only the fields that
  moved, each the next version, and the server's own whole-record pushes
  (protocol 57's `push: "session"` or `"replacement"` snapshots, answering no
  ask and consuming no ask mark) when the server's events remake one. `usage`
  is the exception: it is a scan, answered once per subscribe, and `dictate`'s
  take is frames rather than a record. The client acts through the same
  command bus.
  The [socket page](./socket.md) is the protocol, and
  the full set of surfaces the client can draw is catalogued in
  [the client's pages](./ui/client/index.md), which are kept in step
  with the code.

forge never calls the Anthropic API itself. It spawns an engine binary and
talks to it - the certified `claude-headless` port by default, or the
`claude` CLI when something names it - so the engine stays the thing that
runs the agent loop.

## It is not a port of the Python SDK

forge-sdk and Anthropic's Python `claude-agent-sdk` speak the same wire:
the stream-json contract the `claude` CLI defines and the certified
`claude-headless` port replicates. That is the whole of the relationship:
no shared API shape, no parity target, no matching method names.

The practical consequence is that forge-sdk's public surface is
whatever serves the rest of this workspace, and it changes when that
need changes. If you are looking for a drop-in Rust equivalent of the
Python SDK, this is not that.

The reference CLI's stream-json wire shapes are the baseline, and the
certified port replicates them. forge's host-native tool transport
(`hostTools` in the initialize control request, `host_tool_call` requests
answered by the host) is forge's own extension of that wire, declared only
to the built-in engine (`engine = "forge"`), and the `claude` CLI does not
speak it. Byte-for-byte parity with the reference CLI - the exact JSON
spelling and key order its serializer produces - is no longer required. The
[wire contract](./wire-contract.md) page covers how that is enforced.

## Scope, honestly

forge was written for one person's use across a few machines. That
shows in places: development is macOS-first, the security model assumes
a single trusted user, and the configuration file is hand-authored
rather than managed through the UI. It is open source because the code
may be useful to read or build on, not because it has been generalised
for arbitrary deployments.

One behaviour is worth knowing before you run it:

- forge takes an exclusive lock on a config directory, so a second
  forge on the same config directory is normally refused at boot. The
  guard is best-effort and warns rather than failing if it cannot be
  established.

## API reference

Every crate in the workspace is published as rustdoc at
[the API reference](./rustdoc/), private items included. It is the place
to go when you are reading or changing the code rather than running it.

## Where to go next

- [Install and build](./install.md) to get it running.
- [forge.toml reference](./configuration.md) for the one file forge
  reads for configuration.
- [Architecture](./architecture.md) for how the crates fit together.
- [Contributing](./contributing.md) if you want to send a patch.
