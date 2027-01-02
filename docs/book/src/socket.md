# The socket

forge serves one WebSocket, at `/socket` on the address `[server]`
`bind`:`port` names. It is served from the process that already owns the
sessions, so a client costs a listener rather than a second scheduler, a
second cron store or a second set of connectors.

It serves data and nothing else. There is no page, no markup and no
colouring on it: a client is its own program, it draws everything itself,
and what it gets from here is what the core knows. The changed files cross
as raw hunks - lines with their kinds and their line numbers, bounded and
flagged - never as anything drawn.

## Reaching it

Loopback by default. **forge is reached over loopback or a private
network and is never exposed publicly**, which is the whole reason the
socket carries no authentication: the network is what the access control
stands on, not a proxy in front of a public bind.

**The socket is unauthenticated by design**: any peer that can open the
connection has the core's command surface, and the network bind is what
bounds it. Socket authentication is not implemented; the origin gate checks
only a present `Origin` (a request with none is a native client and is
allowed). The vault's person-present gate - a connection-scoped grant a peer
earns by proving a person is present, with the master password verified at
the vault server or the material a platform authenticator released from the
device's sealed blob (the wrapped blob) - narrows the enrolment doors
without changing that model. The gate covers the user key (the account's
symmetric key that unlocks its vault data) in `vault_enrolment_material`,
`biometric_enrol` when the purpose is `vault`, and `biometric_revoke` when
the purpose is `vault` or omitted (whole-device), while `vault_unlock` is the
door that proves the person present and issues the grant; an enrolment or
revoke for another purpose is ungated and neither needs nor spends a grant,
and one successful vault-purpose enrolment consumes the grant. What remains
socket-trust until authenticated sockets land:
`vault_enrolment_claim` hands the current refresh token to a connection
naming a device whose enrolment row carries the vault purpose (the purpose
string `vault`), while the session holds a refresh token (a locked session
answers the claim with no token); `biometric_release` returns the wrapped
blob (the enrolment bytes sealed under the device's key) for an existing
row; `biometric_rewrite` updates an existing row; and `vault_rotated` goes
to claimed connections (connections that sent `vault_enrolment_claim` for
a row carrying the vault purpose that still carries it at delivery).

**A browser origin must be one of the user's own.** A WebSocket handshake
carries the page's `Origin`, and the server refuses a present origin that
is not the shell's (`tauri://localhost`, `http://tauri.localhost`,
`https://tauri.localhost`), one of the server's own (`http://<bind>:<port>`,
read from the config), a page served on the user's own machine - the
`localhost` name or any loopback IP address, on either web scheme and any
port, in every build - or one the operator listed in
`[server] allowed_origins`. A web client served from another address has
its page origin in that list. **The authority is read as a host and an
optional numeric port, so a lookalike such as `localhost.evil.com` or
`[::1].evil.com` stays refused.** A request with no `Origin` is a native
client - the protocol client, a harness - and is allowed, because browsers
always send one. A refusal happens before the greeting, answers 403, and
logs `socket_origin_refused` with the origin and the peer.

**Every connection records the client that made it.** The server logs
`connection_attached` with the peer, the origin, and the kind that origin
names: `shell` for the Tauri webview's own origins (the page dials from
`tauri://localhost` in the desktop app and `http://tauri.localhost` in the
Android app), `web` for any other allowed page origin, and `native` for a
client that sent no origin. The connection id on that record follows the connection through
`connection_wedged`, `connection_write_stalled`, `connection_writer_lost` and
`connection_ended`, which carry the peer and the seat on screen (`<none>`
when the client had shown nothing). The kind is what says which client-side perf log to ask
for: a shell's `forge-perf.log` is in the Tauri host's app log directory, a
web page's is forge's own `forge-perf-web.log` beside
`forge.log`, and a native client has no page log.

**The connection is kept alive by a ping.** The server pings every 15
seconds and ends a connection whose ping has gone unanswered for 60: a
peer that vanished without closing would otherwise read nothing for ever,
and the viewer it attached as would stay counted on its tab. The pair
is chosen rather than measured. Every WebSocket client answers a ping
itself, so a client needs no code for this; one that stops answering is
disconnected. **What a reconnect must do is the client's own rule, and a
seat is not like every other subject**: forge's clients re-ask the non-seat
subjects they hold and re-attach only the seat they have on screen, leaving
the rest stale until their next click - and a client re-attaching the seat
it is showing must re-send `Showing` too, because the server's showing died
with the old connection and nothing else would spend the seat's marks. **A
seat no socket has ever carried is the exception**: a page can subscribe
before its transport has a socket, and that ask went out on no wire, so the
transport carries it to the first socket it has rather than leaving the seat
subscribed nowhere.

**A seat's stream is numbered on its own counter and belongs to its
occupant's epoch.** Every numbered frame the workspace emits for a seat
carries a `seq` on that seat's counter; a snapshot's `header.seq` says where
the stream stands and the occupant's session id beside it is the epoch those
numbers belong to (the session snapshot table below names the `header`
fields). The client's `RECORD_BACKED` set is the update variants whose effect
a fresh whole-record rebuild carries, which is why a missed-range replay skips
them and a frame naming one needs no replay while the record is stale. Outside
that set sit the record-ignored variants (`RECORD_IGNORED`), no-ops on the
record whose effect other listeners hear from the connection fanout or read
from a patch, and `voice_audio`, drained by its own reader; the record fold
skips both unconditionally. An update outside `RECORD_BACKED` that is neither
record-ignored nor `voice_audio` is momentary - its effect lives only in that
frame, so one that is not delivered or replayed is lost.

**A seat's reconnect fresh answer fills the stretch it skipped once.** When
an ask-bearing `snapshot` answer lands for a seat the client already holds,
in the same epoch, and its `header.seq` is N while the seat's highest drawn
number was `prevLastSeq` with `prevLastSeq + 1 <= N - 1`, the page sends one
`seat_range` for `prevLastSeq + 1 .. N - 1` (an identical range already in
flight shares that frame). A `seat_frames` answer's frames whose number is
at or below the highest drawn number are the missed-range replay: only
variants outside the client's `RECORD_BACKED` set apply through the update
fold - `vault_batch_ask_pending` is inside that set, so the replay skips it
as it skips every record-backed frame. Record-backed frames are skipped
because the fresh snapshot already carries their effect, and record-ignored
or unknown variants are no-ops. The replay is one-shot with no timer and no
retry: a range the server's ring has shed is answered from the transcript's
own rows (chat frames, all record-backed) or comes back with no applicable
frame, and those momentary updates are lost rather than re-asked. Neither a
push nor an epoch change triggers it - a sessionless push has no prior record
and a replacement push opens a new epoch, and an epoch change resets the run
without asking a range.

**A client probes too, with `ping`.** The server's ping proves the peer is
reading; it does not prove the peer will ever hear a close. A half-open
socket - a locked phone, a network that went away - never delivers one, so a
client that only answers would sit `open` for ever and draw pre-drop data as
though it were live. Every client sends `ping` after 15 seconds of quiet, and
the expiry closes the socket so the ordinary reconnect runs. **The page is
handed whole messages only**, so its quiet restarts on every frame and its
worst case from the last one is 15 seconds plus its deadline: about 80
seconds. **The deadline is the server's write bound plus a margin**: a page has
no byte-level event to count, so it waits out a whole frame rather than probing
mid-write, and its 65-second deadline sits above the 60 s write bound below.
**The connection is one task reading and one writing**: a read half that
serves what the client asks, and a write half that owns the socket. So a probe
is read and answered while a frame is being written - but **the pong is a frame
like any other**, and it queues behind the frame in flight. The margin still
covers the write bound.

**The frame is application-level rather than a WebSocket control frame**,
because a browser page cannot send a Ping through its WebSocket API - one
mechanism serves the desktop, the phone and the web build alike, and the
server answers it with `pong` and no workspace involvement at all.

**One frame write is bounded too.** The server ends a connection when a
single write takes longer than 60 seconds: a peer that stopped reading
holds that write open while answering no ping, and TCP can take minutes to
report the socket gone. The write runs on the write half, the task that owns
the socket, so the read half goes on serving commands while it runs. A frame
that was partly written cannot be resumed, so the connection is torn down
rather than the frame retried. The bound sits above the slowest frame
measured - a 3.5 MB snapshot to a slow client, 31.6 s - and matches the
ping's dead bound.

**A connection whose own read half stops is ended as well.** The ping is a
branch in the read half's loop, so it cannot see that loop parked in an
await: a subsystem that never answers leaves the socket open with no ping, no
reap and no error, which is how one freeze went unnoticed for 26.7 minutes. A
watchdog outside the connection's future, in the same task, samples its
progress and ends the connection after four write bounds without one, then
runs the same teardown a clean close does. **Progress is a completed write**,
stamped by the writer on every flush rather than once per loop turn, because
one turn can issue several bounded writes. **A ping counts as sent only when
the writer reports it written and no frame has arrived since it was queued**,
not when the read half queues it: a ping behind a bulk frame owes the peer
nothing until it is on the wire, and a ping the peer already answered owes
nothing at all - so the deadline starts at the write, and only for a ping
still unanswered. Four write bounds also clear the unbounded snapshot
encode the loop performs between writes, so a legitimate long operation
cannot trip it and a healthy connection is never reaped into a redial loop.

## The greeting

The first message a client receives is the greeting, before it has asked
for anything:

```json
{
  "kind": "greeting",
  "version": 67,
  "forge_version": "1.1.25 · abc1234",
  "forge_version_short": "1.1.25+abc1234",
  "settings": {
    "mark": null,
    "theme": null,
    "font": null,
    "dictate": {
      "styling": "semi_formal",
      "structure": "prose",
      "context": "general"
    }
  }
}
```

`version` is the protocol the server speaks; this revision is v67. v59
combined v57 and v58 on one wire. From v57: a `snapshot` carries
exactly one identity - `ask` answering a `subscribe`, or `push` (`session` or
`replacement`) for a whole record the server pushed on a live subscription -
and the `call_output_watch` frame tails a running call's output. From v58: a
dependency wait's blockers are a set and blocks are derived: `waiting.on` is
a JSON array of task ids on board snapshots, archived snapshots,
`tasks_changed` frames and tool JSON (one id per blocker, one-element for a
single blocker; empty for every wait kind written since the blocker-set shape
and for a legacy dependency wait stored with no blocker; a pre-cut
non-dependency record may still carry an id in `on`, which `blocks` and the
board ignore; sorted and deduplicated at write), and a board row gains
`blocks`, the ids of the live rows waiting on it directly, sorted and empty
when none. From v60: the wire surface the client's removed Extensions page
used is gone - the `extensions` subject, the six plugin and marketplace
commands (`plugin_install`, `plugin_update`, `plugin_update_all`,
`plugin_check_updates`, `marketplace_add`, `marketplace_repair`) and the five
`Plugins*` updates (`plugins_inventory_refresh_failed`,
`plugins_cli_action_succeeded`, `plugins_cli_action_failed`,
`plugins_update_run_progress`, `plugins_update_run_finished`). A board row's
wait object (`task.waiting_on`, and an archived row's `waiting_on`) and a
home fleet row's attention item gain an additive optional `raised_at`
timestamp, recording when the orchestrator last re-raised the wait to the
person (the wait's own start stays `since`, the attention item's `at`);
nothing else changes shape.
From v61: a `document_read` answer's `document_kind` carries the HTML and SVG
document kinds (`"html"` and `"svg"`) for the two kinds the viewer renders
sanitized in a Shadow DOM host, with comments on anchored elements, and a
review thread's anchor gains an additive `html` object (absent on code, tree
and Markdown document threads) carrying the author key, quote, prefix,
suffix, occurrence, label and display path; an HTML or SVG read's threads
cross with `resolution: null` and the client viewer places them against its
rendered DOM. From v62: the CLI version view is gone - the home snapshot's
`cli_version` field and the `cli_version_changed` update, with the header's
`claude` build pair and the rail footer's CLI version line; nothing else
changes shape. From v63: the document hand-off ask carries a `reason` - the
asking session's own words for what the reader should do, on
`document_hand_off_pending` and each pending-ask read - and
`documents__hand_off` requires it; `dictate_stream`'s `surface` also accepts
`terminal`, the seat's terminal page (the full set - `composer`, `review`,
`files`, `doc`, `share`, `board`, `terminal` - is in the `dictate_stream`
section below); nothing else changes shape. From v64: the models read is a
status view only - `dictate_models` carries `enabled`, `models_dir`,
`in_use` (each row without `at`, and `from` carries the config key
(`[dictate]`/`[tts]`) and the model variant the key names, or the compiled
default (the compiled pin) - the runtime-pick value (`from: "installed"`
with its `variant`) is gone alongside `at`) and `speaking` (`enabled`,
`models_dir`, `voices`, `voice`) - and the `check`, `updates`, `rows`,
`install`, `activate`, `installed`, `bench`, `results`, `speaking_bench`,
`speaking_results` and `read_aloud` fields are gone with the thirteen
model-lifecycle commands (`dictate_catalogue_check`, `dictate_install`,
`dictate_activate`, `dictate_deactivate`, `dictate_uninstall`,
`dictate_bench`, `dictate_bench_stop`, `dictate_bench_delete`,
`voice_bench_start`, `voice_bench_stop`, `dictate_read_aloud_start`,
`dictate_read_aloud_stop`, `dictate_read_aloud_delete`); nothing else
changes shape. A v63 client reading the v64 record fails on the removed
required `installed` field, the installed-model list - its `modelsFrom`
(`client/src/wire/models.ts`) defaults every removed top-level field except
`installed`, so the v1.2.40 client's Models page (`benchTargets`) and
dictation panel (`roleModels`, both in `client/src/models/view.ts`) throw a
`TypeError` on the absent list (V8 words it `installed is not iterable`)
when the record lands - while its lifecycle command frames are refused as
`dispatch` errors naming the restart. A new client defaults every field its
`modelsFrom` reader takes - the v64 reader reads only `enabled`,
`models_dir`, `speaking` and `in_use`, and ignores the removed fields - so a
server at a skew in either direction never makes it throw; the shipped
v1.2.40 client cannot be changed retroactively. From v65: chat pages, the
subscribe snapshot, settled-turn
deltas and the seat update stream carry main-thread frames only - the
session's own frames, carrying no non-blank `parent_tool_use_id`; a parented
frame is one a sub-agent ran under. A parented `chat_appended` crosses a seat
subscriber as the numbered `dispatch_elided` placeholder (same seq and span,
no content) while the real frame feeds a per-seat, per-dispatch store - one
per sub-agent run, keyed by the tool-use id of its `Task`/`Agent` call -
charged in `[server] conversation_memory_budget_bytes` with the seat's held
copy (the server's in-memory copy of the seat's conversation) and evicted with
it. An expanded agent row reads that dispatch on demand with the new
`dispatch {conversation, dispatch, before, turns}` message, answered by
`dispatch_page {conversation, dispatch, messages, cursor, state}` (state
`frames`, `empty` or `unavailable`, cursor `u:<uuid>`), falls back to the
dispatch's sidecar - the sub-agent's own transcript beside the session
transcript, its `.meta.json` metadata file's `toolUseId` linking it to the
dispatch - on a cold seat
(one whose conversation the server holds no copy of, after a restart, an
eviction or an older session), and watches a dispatch with
`watch_dispatch {conversation, dispatch, watch}` (at most 32 per connection,
set semantics), receiving its new frames as
`dispatch_frame {conversation, dispatch, msg}`. A `chat_appended` in a page
or update no longer carries a dispatched frame. The resume read still folds
the dispatch sidecars so the resumed seat's agent cards restore, while the
history a `connected` update - the seat update that announces an occupant
with its session id and history - carries is main-only: its parented frames
are stripped, as they are from the chat copy seeded from it. From v65: the
vault biometric enrolment and revoke commands are back - the app-level
`biometric_enrol`, `biometric_revoke`, `vault_enrolment_material` and
`vault_unlock` commands - and the home read carries `biometric` (the
enrolment list) and `vault` (the shared session's lock state and idle bound)
again; the enrolment doors are gated by the connection-scoped person-present
unlock grant [the vault enrolment section](#vault-enrolment) describes, and
their wire JSON is unchanged from protocol 45, the last baseline that
carried them; the two updates `biometric_enrolments_changed` and
`vault_lock_changed` move those home fields again, so a home subscriber is
sent the patch when either moves. A v64 server refuses the four commands and
the `dispatch` and `watch_dispatch` messages as unknown, and a v64 client
reading the v65 snapshot draws neither field. `baselines/socket/65/` is the
record a v65 server emits. From v66: the agent row no longer carries
`has_background_work`, and a settings write's change row carries `removed`.
The home snapshot's `agents[]` rows drop the field: the lifecycle now
reports `Running` for a working seat that is not blocked on a person (a
chat turn in flight, a prompt queued for the CLI, or background work the
CLI last reported), with `Attention` still outranking it while a pending
ask is held, and the client no longer promotes background work over the
lifecycle. A v65 client reading a v66 row sees no field (its promotion
reads it as false) and draws the server's `Running`; a v66 client against
a v65 server draws the lifecycle the v65 server states, and the protocol
skew notice names the mismatch. The settings write's `removed` is false on
every set or clear row and true when the change removes a whole account
entry by `settings__unset accounts.<display_name>`; the dock draws that row
as removed from the configuration rather than cleared to its default, and a
v65 client ignores the field. The recorded shape moves with the field, so
the protocol version moves with it. `baselines/socket/66/` is the record a
v66 server emits. From v67: a thread spawn's command and its thread-spawn
reply no longer carry `mcp_families` (forge's tool families are host-native
tools declared to the engine, not an MCP server selected per spawn). A v66
client's `mcp_families` field is ignored (the command carries no
unknown-field guard), and the record pins no `spawn_thread` payload shape
(`frames.json`'s `command_sampled` has no `SpawnThread` entry; [the socket's
own contract](./wire-contract.md#the-sockets-own-contract) describes the
record), so the v67 record's bytes equal v66's: `baselines/socket/67/` is
the record a v67 server emits.
The shape changes move the number. It is fixed rather than
negotiated, because the server changes far more slowly than a client's
visuals do. **Nothing is refused over it**: the client records the server's
number beside its own, and a difference is a fact the surface draws - the
rail footer carries both halves' build and socket numbers, and a mismatch
raises the notice beside them. Connection is never refused over a version.
**No protocol number gates either message**: a client sends its liveness
`ping` and its `vault_enrolment_claim` whatever number the greeting names.
Both messages predate the shipped revision by a wide margin (`ping`/`pong`
since v20, the claim since v40); the skew forge supports is one release
around this v67. A server that predates either message would answer it as a
message it does not know, and with no ask echoed the client attributes the
refusal to its oldest outstanding subscribe, as described below.
**Nothing is negotiated in either direction**: the server reads no version
from a client, because nothing a client sends carries one.

Every skew sentence says what the wire can carry. This client's build and
the command that updates the stale half are always named. The server's
build is named where the greeting carried it: a server ahead carries it,
and an older one may speak a protocol from before the field existed.

`forge_version` and `forge_version_short` are the build serving the
socket, the full stamp and the short one; the header draws the short one as
its `server` build. They ride here because the greeting is the only channel
both halves are guaranteed to have, so a skew that could name only a number
would name nothing a person can act on.

`settings` carries `forge.toml`'s `[client]` keys: the three names
`mark`, `theme` and `font`. They are a client's settings rather than this
server's, and the greeting's copy is the pre-attach handshake. **The
settings frame beside it is what the client's axes read**, so a reload can
re-theme an open page without a reconnect. A `null` is not a
failure: it means the built-in. The browser's idle clocks are the server's
and live under `[browser]`; they are not carried here.

`settings.dictate` is `[dictate]`'s three prompt axes, and it is a
DEFAULT rather than a state: a client that captures its own audio holds
the values in force per seat, so this is what its panel draws as unset
and what its reset row returns to. Each take carries the values it
normalized by.

## The effective config

A `settings` frame follows the greeting in the same open, and is pushed
again to every connection after each applied reload:

```json
{
  "kind": "settings",
  "document": {
    "fingerprint": "0123456789abcdef",
    "areas": [
      {
        "id": "server",
        "keys": [
          {
            "path": "server.port",
            "leaf": "port",
            "group": ["server"],
            "pattern": "server.port",
            "kind": "number",
            "value": 8790,
            "class": "restart",
            "edit": {
              "kind": "number",
              "required": true
            }
          }
        ]
      }
    ]
  }
}
```

`path` is the concrete key, with the instance where the table repeats
(`accounts.Subspace.token`). `leaf` is the key's own name as the document
carries it, and `group` the instance names the key belongs to - an account, an org
and a project, a Slack table and workspace, a model, a server table - or an
empty list when the area's keys do not repeat. Both are the server's,
because a name can contain dots (a model slug, an env var, a display name)
and a reader cannot cut one from `path`. `pattern` is the catalogue pattern
the key fills (`accounts[].token`), which the writer uses to locate the
TOML item without re-parsing a display path. `kind` is the value's shape:
`string`, `number`, `bool` or `list`. `class` is one of `live` (read on its next use), `next_session`
(read when a session or a connection opens) or `restart` (built once at
boot). The class catalogue in `crates/forge-workspace/src/settings.rs` is
the one source for the frame and for the reload's own summary.

`fingerprint` is a digest of the raw file text the document was built
from. `edit` describes how the key may be edited: `kind` is
`string`, `number`, `bool`, `enum` or `list`; `allowed` holds an enum's
accepted names and is absent when the key has none; `required` says the
key may not be unset, so an emptied optional string clears it while a
required one keeps its value; and `group` names the repeated entry the
key belongs to (`account`, `project`, `slack`, `model`, `org`), absent
for a table's own keys.

**Values cross as the file loaded them, unredacted.** The socket is
reached over loopback or the private network, and that boundary is the
decision; the server never writes a settings frame to the tracing log.
There is no settings read verb: a connection attaching while a reload is
in flight reads the current load from the next push, and the attach frame
always reflects the current one. The document is built once per load and
shared by every connection.

The frame is server-wide rather than seat-scoped. It carries no seat, it
is delivered to a connection that has subscribed to nothing, and it
arrives again on every reconnect.

## Writing the config

Every write goes through one validated writer: it preserves the file's
comments and order, replaces the file by rename in the destination's own
mode and through a symlink, and its guards live on the server, so a
hand-rolled caller cannot force them. The fingerprint in the document is
the raw text the load was taken from; a write whose file has moved since
is refused, and the file is read again after the temp file exists and
before the rename, so a file that moves in that window is refused too.

**The settings [host tools](./architecture.md#the-host-native-tool-families) - forge's own tools, declared to the engine and answered by the host - are the config's writer.** A `settings__set` call
carries one or more edits - a section's mutually required keys go in the
same one - and a `settings__unset` call one clear or, for a declared
account's entry path, one removal carrying the removed row and each org list
row that names it. Either parks as
`settings_write_pending` on that seat, carrying every key with the value it
holds now and the value the write would leave, except an account's token
and the gateway credential env keys in the removed account's `env` table
(`ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY`),
which that frame carries as `<masked>` rather than its value; the record is read
from the file's own table; a row that removes
a whole account entry carries `removed: true` with `unset: true` and
`proposed: null`, which the dock draws as removed from the configuration; the
blocked tool call waits for `respond_settings_write { key, id, approved }`. The batch is
validated against the loader before the prompt is minted, so a save the
file would refuse is refused without asking. Approving applies the whole
batch through the save path above and the watcher's reload push follows;
declining writes nothing. A `settings_write_resolved` names the ending, so
a view that did not answer it can close the dock.

**A vault call parks the same way.** Every single-tool `vault__*` call parks
as `vault_ask_pending` on the seat, bar the refusals that need no person (a
`custom:` field with no name and a field that cannot be typed are refused
before any card exists, and an unlocked fill on an item whose organization
key the session does not hold or whose URI fails to decrypt (the refusal
texts are below)) and bar an identical repeat read by the same seat
while the shared session stays unlocked, which reuses its cached approval
with no card, no `vault_ask_pending` frame and no pending-request bump (the
seat's `pending_request_seq` counter rises for every parked ask; a cached read
adds no pending entry and does not move it), runs live against Vaultwarden,
and audits `cached`. Identity is per key: search by normalized query
(trimmed and lowercased), effective limit (default 20, clamped 1 to 100) and
`detail`; folder list one per seat; get metadata and each
field separately; fill by item, field and a tab origin among the item's
URI origins (a mismatch fill is never cached); attachment_get by item,
attachment and destination (the caller's spelling
together with the resolved destination path the card draws, which shows the
resolved path with ` (given as <spelling>)` when the spelling differs: two
spellings of the same path are distinct keys, and a changed resolved path
re-approves). Writes are never cached and
clear the entries they could affect just before their server send. The cache
clears on any vault lock, a `[vault]` reload that rebuilds the session, and a
process restart. A despawn, a close, a cascade and a failed transition that
releases the slot always clear that seat's entries. A spawn or heal attempt
that fails before the seat connects also clears them, unless a live
replacement already owns the slot (a new session already spawned for that
seat and not yet released); a failed task records the failure on the seat
before it releases the slot - when it exits before connecting, or in Drop
before answering its teardown - so a racing spawn that registers first still
clears at registration. A spawn refused before it is admitted - its label
already live, its previous despawn still cleaning up, the project's thread
cap reached, or its worktree already claimed or shared with another project -
leaves them alone; admission completes once those four checks pass. An
admitted spawn refused or failed before connecting clears them, including a
later refusal when git cannot create the thread's worktree (the
worktree-obstacle refusal). A fresh spawn (a new occupant rather than a
resume) for the same label after a crash clears the seat's entries as it
starts, before the new occupant can be seen on the seat, so even a crashed
occupant that still owns the slot cannot pass its approvals on. `/new` and
`/resume` on a live seat keep a seat's approvals, as do a connected
occupant's crash exit while a heal is pending and
the heal's resume spawn; a `/new` on a seat with no running session (including
a handoff's fresh start naming its successor id, a new thread conversation a
handoff starts under that explicit id rather than a resume of the stored one)
is a fresh spawn and clears them, while a `/resume` on a seat with no running
session keeps them. A death forge will not heal (healing off, a seat that
cannot be healed such as an ad-hoc seat with no stored row of its own, or
during shutdown, attempts used up, or the seat's project no longer configured)
clears them only while the dying task still owns the slot (a stale death from
a superseded task clears nothing, and a stopped seat's death - a seat
deliberately stopped by a close or despawn - clears nothing), so a stale
death cannot clear a live successor's own cached approvals; what stops a
replacement occupant inheriting them is the fresh-spawn registration clear
above. An unlocked fill on an origin outside the item's URI origins parks
its card with the mismatch called out: the summary reads `type <field> for
<item> into <tab> - origin mismatch: the item's URI is X; approving also adds
<tab> to the item's URIs` (`the item's URIs are X, Y` for several, `the item
has no URI` for none; a non-login item, which cannot store a URI, omits the
approving clause), where `<item>` is the item's quoted name or `item <id>`,
`<field>` is the field name, `<tab>` is the tab's origin, and X and Y are
the item's distinct URI origins (scheme, host and port), and approving types
the value and appends the tab origin to a login item's URI list so a later
fill on that origin is a matched fill (the primary URI stays; a login with
no URI at all gains the origin as its primary), answering `{filled: true,
field, remembered_origin}` (that origin string; an origin already listed
skips the write and still answers it, and a non-login item (a card or note,
or a login that stopped being one before the run) adds no URI and answers
`{filled, field}`); a matched fill's card carries the ordinary summary
`type <field> for <item> into <tab> (the item's URI is X)` (`the item's URIs
are X, Y` for several) and returns `{filled, field}`, and a mismatch fill is
never cached and seeds no cached approval. The remember write runs before
the typing: a failed key check before the write or a failed write returns
the write error (`the operation did not run: ...`, or `the server answered
but the reply could not be read; check before retrying: ...` when the
write's success reply could not be read) and types nothing; a typing failure
after the write returns an error naming the origin added and the typing
failure (`was added to the item's URIs`, or `was already among the item's
URIs` when the origin was already listed and the write was skipped); the
value typed is read from the item as the remember step left it, and when
that read fails the call types nothing and returns `the origin <tab> was
added to the item's URIs, but the value could not be read: ...` if the write
added it, or the plain read error otherwise (a decrypt failure there locks
the session). vault__update rewrites the primary URI and the URI-list entry
that held it, so a remembered origin that became the item's primary is
replaced by `vault__update patch.uri`; an origin appended beside an existing
primary is removed in the Vaultwarden web interface. A tab whose origin
moved away from the origin the card named refuses without typing and
remembers nothing: `the tab's origin changed; nothing was typed` on a
mismatch card or when the tab moved to another of the item's origins, while
a matched or locked card's move to an origin outside the item's URIs keeps
the mismatch answer (`the tab is on X but the item's URI is Y; nothing was
typed`, or the no-URI refusal). A locked session defers the check until
unlock and runs it before typing (the approved card was already spent, and a
mismatch types nothing, appends nothing, leaves the session unlocked and
draws no retry card; a later vault__fill call on an origin outside the
item's URIs parks the mismatch card, or the no-URI card for an item with no
URI); on the locked path an item with no URI whose key the session holds
refuses with `the item has no URI, so there is nothing to check the tab
against`. An unlocked fill on an item whose organization key the session
does not hold refuses before any card: with a URI it answers `the item's URI
could not be read, so there is nothing to check the tab against`, and with
no URI it answers with the vault's missing-key error; a URI that fails to
decrypt (a corrupt value or a rotated key) refuses before any card with the
crypto error and locks the session. On a locked session the key-free card
parks first and the item fails at run after unlock with the vault's
missing-key error when the item's organization key is missing (with or
without a URI), or with the crypto error and locks the session when a URI
fails to decrypt, typing and remembering nothing.
The draft (`VaultDraft`) draws no
secret: the tool; on an open session it draws the item's name and id, while
a locked card shows the id in place of the decrypted name for a card naming an
existing item or folder (its summary names the id), a create or folder-create
card draws the caller-supplied name, a folder-update card the folder id and
the new name, and a search card its query, since none of those needs
decrypted metadata; the field or masked diff, where a reveal's plaintext will
land (`destination`, the private temp directory), an attachment read's id
(its vault-side name and size only once the session is open), an attachment
put's local file name and size (the replaced attachment's name only once the
session is open), and whether the shared session is locked. The blocked tool
call waits for `respond_vault_ask { key, id, answer }`; the answer is
`approve`, `send_back` with a note, or `decline`, plus the unlock material
when the card
asked for it: the master password and 2FA code, or the refresh token and user
key a platform authenticator released. **A locked card's approval unlocks
the shared session and runs the operation in one step**: the answer carries
the unlock material (the master password and 2FA code, or the refresh token
and user key a platform authenticator released) and the blocked call waits
for that one answer; when the unlock succeeds the operation runs directly,
with no second card. The locked draft carries only what needs no keys (for
an existing item or folder, the id in place of the decrypted name; a create
or folder-create name, a folder-update id and new name, and a search query
as above; the field, masked diff, destination, attachment local name and
size, and a fill's tab origin). The item's name is decrypted after the
unlock, so the audit JSONL line records it in `item_name` (the line's fields
are `at`, `caller`, `tool`, `item_id`, `item_name`, `field`, `decision` and
`result`, with `query` added on a search line, so a non-search line keeps
exactly those eight base keys; `decision` is `approve`, `cached`, `decline` or
`send_back` and `result` is `ok` (`ok: remembered <origin>` when an unlocked
fill appended the origin to the item's URIs), `not run` or a failure string,
so the decrypted name reaches the audit line, never a summary), and
the operation's own result carries it where the tool returns an item name
(for example `vault__get`, `vault__update`, `vault__trash`, `vault__restore`,
`vault__search`, `vault__folder_list` and `vault__folder_delete` carry names;
`vault__create`, `vault__folder_create` and `vault__folder_update` return the
caller-supplied name; `vault__fill` returns `{filled, field}` (a locked fill
never remembers; the `{filled, field, remembered_origin}` shape belongs to
the unlocked login mismatch fill),
`vault__attachment_get` `{path, size, sha256}` and `vault__attachment_put`
the attachment file's own name only, so none of those three carries the item
name; a single tool's result is the operation's own payload, while a batch
result row's `summary` carries the refilled summary, as the batch section
states). A fill's origin check on the locked path runs after the unlock
before typing: a mismatch answers `the tab is on X but the item's URI is Y;
nothing was typed` when the item has one distinct origin, or `the tab is on X
but the item's URIs are Y, Z; nothing was typed` when it has several (origins
are deduplicated, so URIs naming the same origin count once); a tab whose
origin moved to another of the item's origins than the card named answers
`the tab's origin changed; nothing was typed`, while a move to an origin
outside the item's URIs keeps the mismatch answer above; an item with no URI
whose key the session holds answers `the item has no URI, so there is
nothing to check the tab against`;
it types nothing, appends nothing, leaves the session unlocked and draws no
retry card; a later vault__fill call on an origin outside the item's URIs
parks the mismatch card with the callout (or the no-URI card for an item
with no URI). A refused unlock that a retype fixes settles the spent card as
approved, records the failure class in the audit, and re-parks a failure card
under a fresh id whose headline `summary` is the refusal
sentence; the card re-parks from the draft as it was parked, so a card
parked on an open session keeps the item name it already showed (its old
summary is replaced by the refusal sentence) and a card parked while locked
stays key-free. Its retry unlock runs the
already-approved operation with no further approve card. The retry applies
only to the `LoginRefused` (`the master password was refused; type it again
to retry`), `ReleaseRefused` (`the device unlock was refused; enter the
master password to retry`) and `Locked` (`the vault locked while the card
waited; unlock it again to retry`) refusals; the `Locked` refusal class is
the lock overtaking the unlock's own network work, distinct from the terminal
`Locked` error (`the vault session is locked; the next call asks for the
master password`); any other unlock failure
(prelogin, sync, key or transport) ends the call with the tool row's error
and parks no retry card. A card drawn
unlocked that locks while it waits and is answered without unlock material
re-parks a failure card naming the lock (`the vault locked while the card
waited; unlock it again to retry`), whose retry unlock runs the operation;
an approval carrying unlock material offered on the card itself opens the
session in place and runs the operation. An approval carrying no unlock
material on a card parked locked answers with the `Locked` error (`the vault
session is locked; the next call asks for the master password`) and runs
nothing. A second relock after that retry fails the call with the same
`Locked` error. A single `vault__get` whose requested fields had none already
approved and whose reveal root a lock cleared while the card waited is not
re-prepared: the write fails with `the vault locked while the card waited;
nothing was written`; batch reveal slots are re-prepared and confirmed. A
partly cached reveal card is the exception: when it was parked while unlocked
and the session locked while it waited (whether it is still locked or an
unlock opened it again in the meantime), or a write to the item or a changed
revision or deleted state invalidated its cached fields while it waited, the
gate discards the answer, including any unlock material it carried, without
running, re-parks a fresh full-field card against a fresh reveal destination,
and only that card's approval runs the operation and caches all fields; a
cardless cached reveal cannot cross a lock because the lock clears the cache.
The discard appends its own audit line (`approve` with a `failed:` result
saying it re-parks a full reveal card) beside the fresh card's line. A cached
read whose approval becomes invalid while it is running - the vault locks, the
seat is cleared, or a write clears the item or search - aborts without typing,
writing or returning decrypted content, audited `cached` with a `failed:`
result. A `[vault]` reload during or after the unlock fails the call
with `the vault configuration changed while the call was parked; nothing ran`
(the `SESSION_CHANGED` error) and runs nothing. A card id is
spent as its answer lands, so a late or duplicate answer is refused and
cannot run the operation twice or settle another card. A decline or a
send-back runs nothing. `needs_unlock` is stamped from the live session on
every read, so the other parked cards re-base to ordinary approve cards, and
the unlock
pushes a restamped `vault_ask_pending` for each parked card whose lock stamp
(the `needs_unlock` value the parked frame carried) changes (a card whose
stamp already matches the live state is not re-sent); a relock pushes the
restamped frame the other way only from the paths that rebase the parked
cards' registry - a decryption failure under the key the session already
holds (meaning the account rotated its keys), a manual lock, or an operation's
completion that finds the session locked - while a failed refresh during
prepare or a post-unlock refill locks without restamping parked cards, and
the client follows that lock through `vault_lock_changed`. The wire update
`vault_ask_resolved` names the ending (`approved`, `sent_back`, `declined`
or `abandoned`) and clears the card. The tracing log records
`vault_ask_resolved` for an answered card and `vault_ask_abandoned` for an
abandoned one. **The
answer is a local channel**: it travels the same connection the card came
over, and the password's privacy is the socket's - `[server] bind` is the
boundary, so a vault answer is only meaningful over loopback or the private
network the config names. **The socket stays unauthenticated by design**
(see [Reaching it](#reaching-it)): the enrolment doors' person-present
grant narrows the enrolment commands without changing what the bind
protects.

**A batch of vault calls parks as one card.** A `vault__batch` call takes up
to 50 actions, each one of the thirteen single tools. Every batch is
validated and prepared whole before any card exists, whether it ends up
cardless or carded: every action's arguments are parsed against its own
tool's closed schema, its secret file routes and attachment upload file are
resolved and read, its reveal destination is resolved, and the create
type-field check, reveal field validation and attachment checks run (a
patch's item-type check runs only when the action runs, after approval). A
batch whose every action is an already-cached read by the same seat while the
shared session stays unlocked runs with no card and no
`vault_batch_ask_pending` frame, audits every action `cached`, and returns
the normal `{results:[...]}`; a batch that is not all-cached parks as
`vault_batch_ask_pending` on the seat (below). The
first invalid action refuses the whole batch at prepare, naming
its position and tool, with nothing parked and nothing audited (a
prepare-time fetch failure for an action whose seat holds a cached candidate
still writes one `cached` line with result `failed:<class>` before the batch
errors; an invalid or refused action without a candidate writes none). The
attachment files an `attachment_put` action reads count against the single
attachment cap across the batch: the total prepared bytes may not exceed
525 MiB
(`MAX_ATTACHMENT_BYTES`), and the action that crosses it refuses the whole
batch at prepare, naming its position and tool. An unlocked fill row whose
tab origin is outside the item's URIs (or an item with no URI) still parks
the batch card, with that row's summary carrying the origin mismatch callout
and, for a login item, `; approving also adds <tab> to the item's URIs`;
approving runs the fill and appends the tab origin to the item's URIs like
the single tool (the row's result adds `remembered_origin`, whether the fill
wrote the origin or found it already listed; a non-login item adds no URI
and answers `{filled, field}`), and a mismatch fill is never cached. While
the shared session is
locked, the checks that need the keys - item lookups, the fill origin match
and the decrypted names the card draws - are deferred: the batch parks with
what can be known without keys (the fill action still reads the tab's
origin) and a row naming an existing item or folder draws the id in place of
the decrypted name (a create or folder-create row draws the caller-supplied
name, a folder-update row the folder id and the new name, and a search row
its query; the field, destination, masked diff and fill origin still draw),
the unlock refills the item names: the result rows' `summary`
carries the refilled (decrypted) summary and each action's `result` is that
tool's own payload (carrying the item name only where that tool returns one,
as the single-call paragraph states), and the audit JSONL lines record
the decrypted `item_name` (their fields are `at`, `caller`, `tool`,
`item_id`, `item_name`, `field`, `decision` and `result`, with `query` added
on a search line, so a non-search line keeps exactly those eight base keys;
`decision` is `approve`, `cached`, `decline` or `send_back` and `result` is
`ok` (`ok: remembered <origin>` when an unlocked fill appended the origin to
the item's URIs), `not run` or a failure string, so the line records the
name, not a summary; a batch card restamped by another call's unlock keeps
its as-parked rows), and a deferred check that fails at run - a fill's origin
mismatch, a tab whose origin moved to another of the item's origins than the
card named (`the tab's origin changed; nothing was typed`), or an item with
no URI among them - fails only that item while the rest still run and
remembers nothing. Approving a batch card runs the actions in the listed
order, caches each read action that ran and succeeded under the lock
generation captured at
its prepare (a card whose wait crossed a lock runs its reads but seeds
nothing) and never a write, and audits every row
`approve`; a decline or send-back runs nothing, caches nothing and audits
every row `decline` or `send_back` with result `not run`. A batch that is
not all-cached parks as `vault_batch_ask_pending` on the seat, carrying one
`VaultBatchDraft`: the `id` the answer is addressed by, the headline
`summary` (the count line `N vault actions, applied in order`, or `1 vault
action, applied in order` for one action; on the destination confirmation
card below, `the reveal destination moved; approving runs the batch at the
new destination`; or the refusal sentence when a refused unlock
re-parks it - `the master password was refused; type it again to retry`, `the
vault locked while the card waited; unlock it again to retry` or `the device
unlock was refused; enter the master password to retry`, with the retry card
re-parked from the rows as they were parked, so a card parked on an open
session keeps its rows' item names and summaries while its headline becomes
the refusal sentence, and a card parked while locked stays key-free),
`actions` in the agent's order, and `needs_unlock` stamped from the live
session as a single draft's is. Each action carries the same draw facts a
single `VaultDraft` carries, without its own id or unlock stamp: `tool`,
`summary`, and the optional `item_id`, `item_name`, `field`, `destination`,
`masked_diff` and `attachment` (omitted when absent), and the draft carries
no secret value. In the seat's `pending_asks` the ask's kind is `vault_batch`;
its needs-you kind - the seat row's `pending` field, a
`PendingInteractionKind` - stays `vault`. The blocked tool call waits for
`respond_vault_ask { key, id, answer }` with the batch's id and the same
answer shape as a single call, and the wire update `vault_ask_resolved`
names the ending by that id (`approved`, `sent_back`, `declined` or
`abandoned`), clearing a parked batch as it clears a single call. The tracing
log records `vault_ask_resolved` for an answered card and
`vault_ask_abandoned` for an abandoned one. **The unlock is the single
gate's, once for the whole batch**: a locked batch card's approval unlocks
the shared session and runs the actions in the agent's order, with no second
batch card - except a destination confirmation when a reveal destination
moved. The trigger is any lock or cleared reveal root that makes the vault
ask gate re-prepare a batch `get`'s stale reveal directory (including a lock
during or after the post-unlock refill), not only a lock during the batch
card's wait. When that happens, the vault ask gate parks a second
`vault_batch_ask_pending` card under a fresh `id` whose headline `summary` is
`the reveal destination moved; approving runs the batch at the new destination`;
the blocked call waits for
`respond_vault_ask { key, id, answer }` addressed to that new `id` (not the
original batch id). Its rows carry the refreshed destinations, names and
summaries; the card parks on an unlocked session.
Nothing has run before this card: the `get` runs only after the confirmation
is approved, and when no destination changed there is no second card. A
decline or send-back at the confirmation card runs nothing (the whole batch
is audited `not run`). A retry card from it re-parks from the as-parked rows
with the confirmed destinations, never the names or summaries the unlock
refilled. A lock that leaves the session locked before the confirmation card
can park fails the batch with the `Locked` error (`the vault session is
locked; the next call asks for the master password`) before any action runs
and parks no confirmation card. A lock during the confirmation card's wait
that clears the root re-parks a failure card naming the lock (`the vault
locked while the card waited; unlock it again to retry`) when the
confirmation's approval carries no unlock material, and fails the batch with
`the reveal destination moved again; nothing ran` when the card's own unlock
opens the session but the refreshed destination moved again, the audit
recording the same. The locked
card's rows carry only what needs no keys: a row naming an existing item or
folder draws the id in place of the decrypted name (its summary names the
id), a create or folder-create row draws the caller-supplied name, a
folder-update row the folder id and the new name, a search row its query,
and a folder-list row no item; the field, destination, masked diff and fill
origin are still drawn. The refill after unlock supplies
the decrypted item names: the result rows' `summary` carries the refilled
summary and the audit lines record the decrypted `item_name` (a fill row's
summary also carries the item's URI origins as `(the item's URI is X)` for
one distinct origin or `(the item's URIs are X, Y)` for several; actions with
no decryptable item stay as they were) while the
headline stays the count line. If the session locks while the batch card
waits, the client
follows `vault_lock_changed` and draws the unlock fields on it: an approval
carrying unlock material offered on the card itself (a typed master password
with its 2FA code, or the refresh token and user key a platform authenticator
released) opens the session in place and the already-approved batch runs; an
approval carrying none on a card parked locked answers with the `Locked`
error (`the vault session is locked; the next call asks for the master
password`) and runs nothing, while a card drawn unlocked that locked while it
waited re-parks the
batch card as a failure card naming the lock (`the vault locked while the
card waited; unlock it again to retry`), and its retry unlock runs the batch
without a further batch-approval card. A second relock after that retry fails
the batch with the same `Locked` error. As on a single call, a refused
unlock that a retype fixes (`LoginRefused`, `ReleaseRefused` or `Locked`, the
same three sentences a single call's retry card names; the `Locked` refusal
class is the lock overtaking the unlock's own network work, distinct from the
terminal `Locked` error) settles the spent card
as approved, records the failure class in the audit, and re-parks a failure
card naming the refusal whose retry unlock
runs the batch without a further approval card; its retry card re-parks from
the rows as they were parked (a card parked on an open session keeps its
rows' item names and summaries, while its headline summary becomes the
refusal sentence; a card parked while locked stays key-free); any other unlock
failure (prelogin, sync, key or transport) ends the batch with the tool row's
error and parks no retry card; a
late or duplicate answer to a spent id is refused and cannot run the actions
twice or settle another card. A `[vault]` reload during or after the unlock
fails the batch with `the vault configuration changed while the call was
parked; nothing ran` (the `SESSION_CHANGED` error) and runs nothing. An
unlock pushes a restamped `vault_batch_ask_pending` for each parked batch card
whose lock stamp changes (a card whose stamp already matches the live state is
not re-sent); a relock pushes the restamped frame from the paths that rebase
the parked cards' registry - a decryption failure under the key the session
already holds (meaning the account rotated its keys), a manual lock, and an
operation's completion that finds the session locked (including an idle-bound
lock detected there); a failed refresh during another call's prepare or
during a post-unlock refill locks the session without restamping parked cards,
and the client follows that lock through `vault_lock_changed`. After
approval the actions run in the listed order, one after another; a failed
action does not stop the
rest, and the tool's result is
`{results: [{index, tool, summary, outcome, result|error}]}` in that order:
`index` is the 1-based position (an integer), `tool` the action's wire name,
`summary` the row's summary, `outcome` `applied` or `failed`, and either
`result` (the named single tool's own JSON result) or `error` (a string);
`is_error` is true when any action failed while the JSON body stays. Most
failed write actions' `error` carries the operation's outcome class in prose
- `the operation did not run: ...` when nothing ran, `the server answered but
the reply could not be read; check before retrying: ...` when a success status
came back with an unreadable reply; a write that landed or partly landed
returns a plain message naming what landed (a create returning 2xx with no id,
an attachment upload failing after its slot exists), a transport error sending
a write before any step landed is wrapped `the operation did not run`; a
transport error reading the write's own success reply is the unreadable-reply
class; a transport error after a landed step keeps the plain landed message. A
read the tool makes before its write keeps its own error text when the reply
is unreadable; the exception is the fresh server sync a write runs just
before sending to confirm the account's wrapped user key has not changed,
whose failure is wrapped `the operation did not run`. A failed read or a
refused fill returns the operation's plain error text. The class is in the
prose, not a JSON key.
A declined or sent-back batch returns a plain refusal error, not a `results`
list. The secret file keys (`password_file`, `notes_file`, `totp_file`,
`number_file`, `code_file`, `custom_fields_files`) and the `generate` flag
(a boolean that mints the password in process) sit inside each action's
`args`, not at the batch top level. A `vault__get` action with `fields` in a
batch lands in its own private subdirectory under the session's reveal root,
so two gets in one batch keep both sets of files; the next reveal (single or
batch) or a vault lock clears the previous plaintext, and a clean process
exit removes the temp directory (a killed process leaves it under the temp
root until the OS clears it). A lock or cleared reveal root that makes the
vault ask gate re-prepare a batch `get`'s stale reveal directory (including a
lock during or after the post-unlock refill) parks the destination
confirmation card above naming the new destination before the batch runs;
when no destination changed there is no second card.

### Vault enrolment

**A device's vault enrolment is created by a person's press and kept
current over the socket.** Enrolment is never automatic: the
[vault page](ui/client/vault.md) is its shipped door - the page at `/vault`
draws the clients list and sends `biometric_enrol`, `biometric_revoke`,
`vault_enrolment_material` and `vault_unlock` - and nothing enrols on a lock
frame or a start. The client's biometric gate holds the wrapping key under
the platform authenticator and the core holds the bytes sealed under it.

**The enrolment doors are gated by a connection-scoped person-present
unlock grant.** A connection proves a person present by `vault_unlock`: the
master password verified at the vault server (even when the session is
already unlocked), or released material matched against the session's own
held refresh token and user key (redeemed when locked). A verified unlock
grants that connection alone; refused and timed-out unlocks grant nothing.
`vault_enrolment_material` answers through `reply_to` with the shared
session's current refresh token and the account's user key
(`VaultReleased`) only on a granted connection, else `null` (a locked
session, no `[vault]` configured, an ungranted connection, or an unlocked
session holding no refresh token - its tokens or keys absent, or the refresh
token empty - the state a device cannot enrol from); the read does not spend
the grant and does not extend the idle clock.
`biometric_enrol {enrolment, device, purpose, blob}`
registers one purpose's wrapped blob under the device id the client minted,
creating the enrolment when the id is new and replacing that purpose's bytes
when it is not; when the purpose is `vault` it refuses without the grant
with `the vault must be unlocked on this connection first: unlock it with
the master password or an enrolled device's gesture, then enrol this
device`, and its reply answers `true` when the blob was stored (a store
failure is a refusal rather than `false`); an enrolment for another purpose
is ungated and neither needs nor spends a grant. One successful vault-purpose
enrol consumes the grant, so one unlock enrols one device.
`biometric_revoke {enrolment, purpose}` drops one purpose's blob, or the
device's whole enrolment when `purpose` is omitted; when the purpose is
`vault` or omitted it refuses without the grant with `the vault must be
unlocked on this connection first: lock and unlock it here with the master
password or an enrolled device's gesture, then revoke`; a revoke of another
purpose is ungated and neither needs nor spends a grant. **The revoke
refusal's lock-first wording is advice for the vault page**: a `vault_unlock`
with the master password on an already-unlocked session also verifies the
password and grants, so a client calling `vault_unlock` need not lock first.
A successful revoke of a vault purpose (or a whole-device revoke) clears the
grant of every connection that claimed, released or enrolled the revoked
enrolment - the initiator included when it claimed, released or enrolled it
- while a connection that unlocked and revokes an unrelated device keeps its
grant; revoking the last purpose drops the device's row; a non-vault or
no-op revoke clears nothing.

**A revoke does not rotate the session's refresh token or invalidate
released material**: a connection that still holds the session's current
`{refresh_token, user_key}` can `vault_unlock` with it while it matches the
session, or redeem it at the vault server while the session is locked, earn
a grant and `biometric_enrol` the row back until the token next rotates;
after a rotation the retained copy is stale and the device falls back to the
master password. This rests on the socket's trust boundary: an enrolled
client is trusted, and the update-only rewrite is what keeps a revoked
client from rewriting a row back.

**Each grant is bound to the session instance
its unlock proved, the session lock generation it proved there and a
workspace epoch (a counter bumped whenever every grant is cleared)**: every
lock of the session - a manual lock, the idle timeout, a token-refresh or
key-decryption failure - invalidates earlier grants through its generation,
and an unlock proof in flight across a clear is refused; an explicit lock, a
config reload that rebuilds the `[vault]` session, a revoke that removes a
vault purpose of an enrolment the connection claimed, released or enrolled,
and a connection close also clear grants, while an unrelated config reload
that reuses the same `[vault]` session does not.
**A rewrite is update-only**: `biometric_rewrite {enrolment, purpose, blob}`
replaces an existing row's blob and answers `false` when the id or the
purpose is gone, so a revoked device cannot rewrite its way back into the
list. Its retained released material is a separate matter: until the
session's refresh token next rotates it still unlocks and can re-enrol (see
the revoke paragraph above).
`biometric_release {enrolment, purpose}` answers through `reply_to` with the
sealed blob, or `null` when that purpose is not enrolled - the state a
client falls back to the password on; when the release matched an existing
row carrying that purpose it records the connection's link to the enrolment
before it answers, which is what makes a later revoke clear that
connection's grant; a `null` answer links nothing. A
`vault_unlock {password, two_factor, released}`
is a client's direct unlock of the shared session: the master password with
its optional 2FA code, or the material a platform authenticator released.
When the session is already unlocked it verifies the password at the vault
server, or matches released material against the session's own
refresh token and user key, and refuses a mismatch, so a peer cannot claim
an unlock it never proved. It answers through its reply with
`VaultUnlockOutcome` (`unlocked`, or `refused` with a reason) and zeroizes
the secrets. The home read carries `biometric` (the enrolment list:
each device's id, name, creation time and each purpose with its creation
stamp and its last-use stamp when it has one - never a wrapped blob) and
`vault` (the session's `locked` state and `idle_minutes` bound, or `null`
when no vault is configured), and the two updates `biometric_enrolments_changed`
and `vault_lock_changed` move those home fields and dirty the home subject.
When the session's refresh token rotates - its own refresh, or a release that
redeems it - the core pushes the slot-less `vault_rotated` with the new
token to **claimed connections only**: a client that holds an enrolment
sends `vault_enrolment_claim` with the device id and purpose it sealed, the
core checks the row for the vault purpose (the purpose string `vault`),
marks the connection even while the vault is locked, and hands it the token
the session holds now when it has one. A client
holding this run's material rewrites its blob through the update-only
`biometric_rewrite`; one that restarted without material keeps the token for
its next release, which seals the blob it opens; one that never releases
falls back to the password once. **A rewrite that answers `false` could not
bring the sealed blob current**, and the client sends `vault_lock` so the
shared session locks rather than have a next start discover a stale blob.
The claim is a routing signal inside the socket's trust boundary, not proof
of possession: any peer that holds the id can name it, and the core's
purpose-row check is what bounds what a claim earns.

## Subjects

Everything a client reads is addressed by a subject, and there are seven:
`home`, `board <org>/<project>` (the wire's `{"board": {"org": .., "name": ..}}`),
`archived`, `session <org>/<project>/<label>`, `usage`, `dictate_models`
and `dictate`.

A seat nobody has started is answered at once, not left silent. Subscribing
to one that is not there comes back as an `error` saying so, so a client
never draws an empty snapshot as a broken page. **The subscription stays
live**: the refusal is drawn, and when the seat's session appears the server
pushes its whole record on the same subscription (`push: "session"`), with no
second `subscribe` sent.

## How a message is tagged

**Every message is tagged on `kind`**, which sits beside the message's own
fields rather than replacing them. The bold name in the two sections below
is that tag, so the `subscribe` below is `{"kind": "subscribe", ...}`.

**The two payloads are tagged differently, and this is where a client goes
wrong.** `command` carries one of the core's own `Command` values and
`update` carries a `SessionUpdate`, and those two enums are tagged on the
variant's own name rather than on `kind`:

```json
{
  "kind": "command",
  "command": {
    "cancel": { "key": { "org": "Acme", "project": "proj", "label": "orchestrator" } }
  },
  "reply_to": null
}
```

A command's variant is its name around its field bag - `Command` has 59
variants, 58 of them struct variants; the one unit variant,
`vault_lock`, crosses as the name alone. An update is
the same shape one level in,
`{"kind": "update", "update": {"chat_appended": {"key": ..., "msg": ...}}}`,
and 73 of `SessionUpdate`'s 75 variants are struct variants too. The other
two are why the update payload is not one shape: they are unit variants and
cross as the name alone - `"catalog_loaded"` and `"dictate_availability"`.

## What a client sends

**`ping`** - a liveness probe with no fields. Every client is a page that
sends it after 15 seconds of quiet, and sends one on a return from the
background so a dead socket is caught by the deadline rather than up to a
quiet spell later. **A probe already out is neither asked again nor
re-armed**: a return while one is unanswered leaves its deadline standing, or
a person returning every few seconds would keep a dead link open for ever.
**Any inbound traffic answers it** - a single frame, whole as the page
receives it - and the `pong` exists so a quiet peer is always asked something.
The page closes the socket on its own deadline (65 seconds; worst-case
detection is about 80) and lets the ordinary reconnect
run. The server clears its own keepalive on it like any other frame and
answers with `pong`. **The client probes every connection that has received
the greeting**, whatever number the greeting named. The quiet beat is armed
when the socket opens and re-armed on every inbound frame, so an open
connection is probed after 15 seconds of quiet whether or not a greeting has
arrived; a return probe waits for this connection to have received the
greeting, that is, to have read its greeting frame.

**`subscribe {what, answering, review, ask}`** - answered with a `snapshot` of the
whole subject and the `version` it is at. `ask` is the client's own id for
this read: unique among the asks the client mints and strictly increasing. A
fresh connection starts at 1 and keeps one counter across its automatic
redials. The server treats the id opaquely
and echoes it. The `snapshot` answering it carries the same `ask`, and every
error answering it (a refusal, a bound refusal and a `RELEASED_BEFORE_ANSWER`
alike) echoes it in the error's `ask`, so a client matches each answer to the
ask it sent by id rather than by position. An `error` naming `client_message` for a frame the
server could not decode is the exception: it echoes the raw frame's `ask`
when that frame named one and otherwise carries no `ask`, and a client
attributes an ask-less `client_message` refusal to its oldest outstanding
subscribe. A `client_message` error can also be a decode-failure refusal
naming the protocol skew or a restart, and the server's `why` says so.
**A subscribe is answered exactly once on a live connection**, by a
`snapshot` carrying its `ask` or by an `error` carrying its `ask`. A transient
state is never answered "ask again later": a sessionless seat gets the
refusal now and its record pushed later, and a seat whose conversation copy is
still settling stays pending - without blocking any other read on the
connection - until the copy is current. The server's 240-second fault bound
answers a wedged read with an `error` carrying the `ask` and the words "the
record read did not finish inside its bound"; a reconnect or an explicit user
action is the only re-ask.
**A subscription's client-requested read gets one answer**: from there it
hears `patch` frames carrying only the fields that moved, each the next
version. The server also pushes whole records on a live subscription of its
own accord - a `snapshot` carrying `push` and no `ask` (protocol 57) - and
those answer no ask and consume no ask mark; a push replaces the record and
patches continue from the version it seeded. Neither a push nor a patch asks
the client for a re-read. **A patch that lands before the
subscription's first answer is not a gap**: it is held with the store and
the answer already in flight seeds it, because that read is at least as new
as the patch. Any other number out of sequence is a gap - the client
keeps the record it has and asks for one whole read (`subscribe` again),
once, never in a loop. Nothing is re-sent on a clock: a subject that does
not change sends nothing at all.
The browser is not a capability a client declares: it lives on the server,
and a client attaches to it as a viewer (`browser_view` below).

**`answering` declares whether this client can answer a prompt, and it is
off unless you say otherwise.** Every update reaches every subscriber
whatever its role, and a permission, question or tool ask parks for the
person whoever is attached - a client that connects later reads it from
the seat's `pending_asks`, so a read-only dashboard loses nothing by
declaring nothing. The role decides only the browser and terminal
hand-offs: a client that says it can answer must be able to draw what it
is handed, because with no answerer attached those two fail closed rather
than park a tab or a keyboard nobody can take. A client with a dock to
answer from sets this true, usually in its first subscribe, and the
connection registers with the core accordingly before it forwards
anything.

**The declaration sticks for the connection, and it only goes one way.**
A later `subscribe` that leaves `answering` false does not take it back:
the connection keeps the answering stream it already has, because the role
is what the core counts when it raises a browser or terminal hand-off, and
a client that has drawn a dock once is not made an observer again by a
second message. So say it on the first subscribe and expect it to stand.

**`review` asks for the review page's own read, and it is off unless you say
otherwise.** It is the read that carries the record's `diff` (every other
read answers `diff: null`), and the one that checks the branch diff's base
(`origin/<default>`): it answers the last completed check the store holds
inside its four-minute window, or `base: unverified` pinned to the local tip
when it holds none, and kicks a throttled background refresh whose measurement
answers the next read - so the `diff` the record carries and its `base`
describe one check, drawn without waiting on the network. **A seat with no
session is the one exception**: no watch runs for it to deliver a kicked
check, so its review read runs the refresh and waits for it. A local base runs
no fetch at all - the read probes whether it can lag behind anything and
answers `local` when it cannot. When a fetch cannot run, `diff.base_error`
carries git's own words for why; a failed check is answered for the store's
window rather than retried on the next open. Every other read of a seat that
has a session serves the stores and never checks the base, and carries no
`diff` at all; the base state that crosses on it is the `git` row's `base`
and `base_error`, what the work store holds - the last completed check's
measurement, or the `unverified`/`local` state a review-scoped read decided
and wrote into the store; `null` only before any read has written one. (A
seat with no session is the exception the `pr` row below already states: its
record looks the PR up on the read, because there is no loop to defer that
to.)

**The flag follows the page holding the seat.** A review write or another
client's activity is a `patch` of the record's review rows, not a read, so
the page's own read is the one that checks the base and re-states it. The
page says false again when it lets the seat go. That last one is the client's
own held state rather than a frame - nothing on this wire says "forget the
scope" - so a reconnect after it re-asks an ordinary record.

**`browser_view {seat, tab, reply_to}`** and **`browser_view_page {seat,
target, reply_to}`** - attach this connection to one of a seat's browser
rows (a tab or a person window) as a viewer. `seat` names the seat whose
browser to view; `tab` is a row's number from the `browser_tabs` list,
window rows included, and omitting it takes the asking seat's current tab,
else the profile's first. **`browser_view_page` names
the page instead** - the CDP target id a hand-off carries - and is what a
hand-off's Open and its Retry send, because a tab number names a different
tab after a host replacement. Both answer identically; a page that is gone
is refused with the target and the tabs open now. **The profile
is not on the wire**: a seat's profile is `forge.toml`'s, resolved from the
project's `browser_profile`, else its org's, else `default`. The answer is a
`browser_view` naming the profile's wire id, the profile key and the tab, a
`browser_nav_state` for that tab, and frames as they paint - the newest kept
frame first when one exists, so an attach on a still page draws at once. **A
client that waits for the answer sends `reply_to`**: the attach's own reply
carries `{"ok": true, "profile": ..., "tab": ...}` with what it actually
attached - a request that left the tab out is resolved to the seat's current
one - and `{"ok": false, "why": ...}` when the server refused it, so a
surface that could not open draws the reason instead of a dark page.
Attaching again moves what this connection is viewing: **a re-attach to the
tab it is already on keeps the viewer and the controller role it holds
there**, while another tab or another profile lets the old tab go - and the
role with it - before the new one is attached. **Every attach that lands is
recorded** (`browser_attach` with the profile and tab it took, the profile
and tab it came from, and `same_surface` when the two are the same), and a
refused attach drops whatever the connection was viewing and is recorded too
(`browser_attach_refused` with the tab asked for, what was left and why). A
connection that goes is detached with it. **A hand-off's tab is the tool
call's own**:
`browser_hand_off` names it by the page id its listing printed, an id no tab
carries is refused before any ask is parked, and the ask crosses as the
seat's parked ask carrying both the tab that id resolved to and the page id
itself. **The surface's Open is `browser_view_page`** - the page id rather
than the tab number, because a parked ask outlives the host that minted the
number and a successor host's first tab takes number 1 again. A page that is
gone is refused with the tabs open now; a number-addressed `browser_view` is
still what the strip's own rows send.

**`browser_detach`** - stop viewing the attached tab. Lowering the takeover
sends this: an attached viewer counts as a use, so a lowered surface gives
its viewer up rather than keeping the profile warm. **A connection that
switches tabs does not detach first**: the attach itself lets the old tab go,
so a switch is one message rather than two.

**`browser_resize {width, height, scale}`** - lay the viewed tab's page out
to one viewer's surface: device pixels and the ratio they draw at. **A held
role owns the layout**: while a controller holds the tab only its size
applies, so a watcher's window never moves the page under the person driving
it. With nobody holding the role the layout belongs to the tab's
longest-watching viewer, never to whoever asks - which is what lets a page
lay out its view without taking control, while a second
watcher cannot move the page under the first. A size the page already has
asks nothing, so a re-attach or a re-measure does not move it. **Each
attached viewer's last surface is remembered**: a take lays out the
taker's last reported size at once when it has one; a release, or a
controller or longest watcher leaving, puts the new owner's last
reported size back when that viewer has one and no other tab holds a
controller; with no remembered size nothing moves; no report is needed.
While a recording runs, the size is stored and asked of the ring when
the take ends. The host adopts the size on its next pump and the next
frame is a key frame at it.

**`browser_input {seq, event}`** - one input event from the controlling
viewer. **The wire carries the person's gesture, not the browser's
protocol**: a press, a wheel, a key or inserted text, with the modifier keys
held; the server turns a press and a wheel into CEF's own mouse calls and a
key or inserted text into CDP's `Input.*`. `seq` is the
viewer's own ordering - the server drops an event at or below the last one
the role carried, so a superseded gesture never lands late. **Input from a
viewer without the controller role is refused with an `error` naming
`browser_input`, and a discrete gesture writes `browser_input_refused`.** A
pointer move is a stream: it is refused the same way but writes no record,
because the click that follows carries its refusal. **A gesture from a
connection with no attach is answered the same way** - a discrete one is
refused and writes `browser_input_unattached` - while a move there is
dropped with no answer and no record. **A refused gesture is recorded with
its kind and, for typed text, only its character count**, never the
characters: this browser signs people in.

**`browser_control {take}`** - take the controller role, or give it back.
There is no default controller and no override machinery: a surface starts
controller-less, any attached client takes the role with an explicit
control, and exactly one holds it at a time. A take moves the role to the
caller; the previous holder becomes a watcher and its input is refused from
that moment. **A take that does not land is answered**, with an `error`
naming `browser_control`, and where it failed is which record it leaves: a
connection with no attach writes `browser_control_unattached` (`take`,
`has_browser`, `reason`), while a host that refused the role - a tab that
moved, a session that ended under it - writes `browser_control` with
`landed=false`. **A take that lands writes `browser_control` with
`landed=true`**, and a release writes `browser_role_released` once, when it
actually held the role; a release that held nothing is not an event and
writes nothing. Every viewer of the tab is sent the new state
(`browser_view`), so the same truth is drawn everywhere.

**`browser_nav {back}`** - move through the page's history, the takeover
bar's arrows. **Only the controller's move lands**: a watcher's is refused
with an `error` naming `browser_nav`, the same rule input follows. The answer
is a `browser_nav_state` for the tab, and the same frame is pushed
whenever the page navigates on its own.

**`browser_file_answer {id, files}`** - the files a person chose for a
page's file chooser, each `{name, data}` with the bytes base64. **The bytes
cross the wire**: the host is a windowless process on the server, so the
server writes the chosen files beside the profile and hands them to the
driver's captured chooser (or CEF's own dialog when no driver is attached).
**Only the controller may answer, and only the id the page's outstanding ask
names**; anything else is refused before a byte is written.
An empty list is a dismiss; past 16 files or 8 MiB the whole answer is a
dismiss. The size is a chosen bound, not the wire's: 8 MiB of bytes encodes
to about 10.7 MiB of base64, comfortably inside the 16 MiB inbound bound, so
the cap is there to keep one answer from spending the socket.

**`client_perf {records}`** - one page's own perf records on the web platform.
The records cross as the page serialised them and
are written to `forge-perf-web.log` beside the server's own `forge.log`,
with one rolled copy; nothing answers the batch. The Tauri platform writes
the same records through its own `client_perf` command instead, so this is the
web platform's path only.

**`browser_tabs {seat, reply_to}`** - the strip's rows for one seat: the tabs
of the profile its org and project resolve to. **The answer rides the
reply**, so a client that draws the rows sends `reply_to`:
`{"ok": true, "tabs": {...}}`, where the list is
`{profile, id, up, connected, closing_at_ms, rows}`. `profile` is the key,
`<org>/<name>`; `id` is the wire id the binary frames carry; `up` is whether
the profile's host is running; `connected` is whether any session's driver is
attached; `closing_at_ms` is the idle clock's deadline as Unix epoch
milliseconds, or `null` when no host is up; and each row is
`{number, title, url, owner, person, opener, state, dialog}`. `number` is the
host's own tab number, which frames and input already speak; `owner` is the
session the row belongs to - the one whose calls drive it, or for a person
window the one whose page opened it - as `{org, project, label}`; `person`
(v50) is whether the row is a person window, a popup or new top-level target
the tab tools cannot name or drive, absent from a v49 row and read as
`false`;
`opener` is the row whose page opened this one, or `null` when there is no
live opener - a tab a session owns outright, or a window whose closed opener
was a session's own tab. **A window opened by a window re-points at that
opener's opener**, the page still open, so a closed middle window is never a
number nobody holds; `state` is `in_use` (a call is driving it, or a person has
taken control of it), `idle`, or `held` (a parked hand-off is waiting
on the person in it); and `dialog` is the page dialog holding the tab, as
`{kind, message}`, or `null` when none is open. **The ask is the subscription**: the connection follows the same row
list from then on, and every change is pushed as a `browser_tabs` frame. A
refusal answers `{"ok": false, "why": ...}`; with no `reply_to`, a refusal is
an `error` frame and a success is silent.

**`terminal_view {seat, id?, reply_to}`** - attach this connection to a
seat's terminal as a viewer. The answer is a `terminal_view` frame carrying
the screen as a VT stream and the sequence the byte stream continues from,
then output frames as the shell writes them. **`id` omitted opens the seat's
terminal**, creating it on first use - the person's door on a seat no agent
has touched; a named id that is not the seat's is refused with
`{"ok": false, "why": ...}`.

**`terminal_detach`** - stop viewing the attached terminal. Lowering the
surface sends this, so the idle clock and the viewer count see the truth.

**`terminal_resize {seat, id, cols, rows}`** - the attached surface's size.
The PTY and the server's screen model resize together.

**`terminal_pause {paused}`** - client-driven flow control, so a phone that
backgrounded stops being written to rather than being dropped. **A resume is
answered with a fresh `terminal_view`**: the frames a pause missed are not
replayed.

**`terminal_control {seat, id, take}`** - take the person's control of the
attached terminal (`take: true`) or give it back (`false`). **One controller
at a time, like the browser's role**: a take always lands and the previous
holder is told it lost the role, and a release by anyone else is not theirs
to make. Every viewer hears the result as a `terminal_control` frame. While
a client holds it the terminal tools are refused, exactly as during a
hand-off; lowering the surface or dropping the connection releases it.

**`terminal_close {seat, id}`** - the person's close door: the terminal's
process group is killed and the seat's next open starts a fresh shell.

**There is no profile verb on the socket.** A profile is `forge.toml`'s -
its org's `browser_profile`, or the project's override - so no client names,
closes or deletes one, and a tab is the calls' rather than the strip's: it
opens with a session's first page call - or the host's own boot tab, which
that call adopts - and closes with its session or its host. **A person
window is the page's**: the host opens one under a page's popup, no call
drives it, it outlives the tab that opened it, and it ends with its owner
seat or the host.

**`unsubscribe {what}`** - nothing comes back, because the client asked to
stop hearing. Note that a second plain `subscribe` to one subject adds a
second entry rather than replacing the first, so **one `unsubscribe` drops
one entry**: a client that subscribed twice and unsubscribed once still
hears that subject, and needs a second `unsubscribe` to stop. It is counted
rather than flagged for a reason: two subscriptions to one seat are one
seat still subscribed, and a single unsubscribe must not stop the frames
the other subscription still wants.

**A subscription carries the frames; `showing` below is what spends the
marks.** A client may keep a seat subscribed for a page it is not drawing,
and that alone does not count as a visit as far as the rail is concerned.

**`showing {seat}`** - which seat this connection has on screen; `null` when
it shows none. The last one wins: repeating the same seat is a no-op. Once the
seat is also watched, it is what spends the needs-you diamond and the failure
mark, and one of the two things that spend the death trace - the other is a
prompt the reader themself sent, while a cron's, a peer's or forge's own does
not count as looking. Subscribing a seat does not show it. Nothing answers it,
but a `home` patch may follow unsolicited when it spent a mark and this
connection holds the home.

**`vault_enrolment_claim {enrolment, purpose}`** - this connection holds an
enrolment's sealed blob: the device id the client minted and the purpose it
sealed. The core checks that a row for the vault purpose (the purpose string
`vault`) exists and, when it does, marks this connection for `vault_rotated`
- even while the vault is locked -
and pushes the token the session holds now when it holds one. A refused claim
is silence, and the client's next start falls back to the password. **No
claim goes to a peer that has not greeted**: the greeting is the server's
first frame, identifying it as forge and carrying its settings, and the
greeting handler owns the send for a held claim. A client sends the claim
once this connection has received the greeting, whatever version the
greeting names, and never from the open before a greeting. The claim dies
with the connection, so a client re-sends it after each reconnect's
greeting, and it also re-states it when the session unlocks or the material
is released - a claim only marks the connection it lands on.

**`more {conversation, before, turns}`** - a page of a session's
conversation, by turns. Each turn carries `key` and `messages`, which is
the same shape the session snapshot's `conversation` carries; the grouping
inside a turn is the client's to decide. **A turn larger than the page budget
arrives in pieces**: the page carries its newest rows that fit and its cursor
names the row above them, so `before` can name a row inside a turn rather than
a turn's opening row.

**A fired prompt's row carries its own `cron` block**: `{cron_id,
description?}`, the schedule the dispatch recorded, beside the frame's `uuid`
and outside its `message` - because the prose a reloaded row replays from
holds the prompt and never the schedule that fired it. The live frame carries
the same field from the same record, so both paths draw the row the same way;
a row no schedule produced carries none, and the description is absent for a
schedule registered without one. The same field rides the session snapshot's
`conversation` below.

**`seat_range {slot, epoch, from, to, ask}`** - the frames a seat's stream emitted
between two numbers, for a client that read a gap in them. `ask` is the
client's id for this read, from the same counter as `subscribe`'s - unique
among the asks the client mints and strictly increasing. A fresh connection
starts at 1 and keeps one counter across its automatic redials. The server
treats the id opaquely and echoes it: the `seat_frames` answer echoes it, and
so does a `seat_range` error.
Every numbered frame the workspace emits for a seat is numbered on that
seat's own counter (the unsequenced seat-bearing frames the workspace fanout
emits are the `voice_audio` clip and the five take frames - `dictate_started`,
`dictate_level`, `dictate_transcribing`, `dictate_progress` and
`dictate_ended`, the take family below; the forged delivery turn and the
out-of-band `read_call_output` answer built on the connection carry no seat
number either; `dictate_overrides` is a seat frame and is numbered like the
rest), so a client that reads 5 and then 7 knows exactly one
frame went missing; the seat's `header.seq` says where the stream stands and
the occupant's session id beside it is the epoch those numbers belong to. The
answer is `seat_frames`, and a range the seat's own window no longer holds is
answered from the session's transcript instead. **An `error` naming
`seat_range` means read the seat again**: a seat forge holds no session for,
or one whose occupant has changed since those numbers were minted - a repair
across two epochs would splice one conversation onto another. That error
echoes the range ask's `ask` and the `epoch` that ask named (absent when the
ask named none). A client judges which of its asks a refusal answers by the
range ask's entry in its own record of the range asks it sent: each entry is
stamped with the run generation - the client's own count of stream resets -
that was current when the ask went out. A refusal is active only when its ask
id is still in that record at the current generation; a refusal answering an
ask sent before a reset is spent and ignored. The client does not consult the
echoed `epoch`; the wire type carries it for the record and diagnostics.

**A page read waits for the copy rather than refusing it as not held yet.**
A held copy that is not current yet, or a seat whose first copy has not
arrived, waits on the server's own conversation notifications; the 240-second
fault bound answers `the page read did not finish`, and a busy connection
answers `too many reads are in flight on this connection`. Neither carries a
retry instruction. A seat forge holds no session for is still refused at once
with `forge holds no session for <slot>`, and the session push carries its
conversation.

**A page that cannot be answered is still REFUSED rather than answered empty.**
An empty page carries `cursor: null`, which a client reads as "nothing above" and
stops asking on - so an answer the server could not give would make the seat's
history unreachable rather than merely late. A refusal names its own cause and
carries no retry instruction; a reconnect or an explicit user action is the only
re-ask.

**A cursor below the held window is the exception, and it is answered either
way.** Past its oldest frame the window stops, and the page is read from the
session's own transcript on disk by the ROW the page above stopped at: the
transcript's own bytes, because the frames the CLI streams and never writes
sit between the window's rows and no arithmetic lines the two numberings up,
so a walk from any cursor converges on the same descending chain of rows.
The transcript read's cap is `turns * SPAN_ROWS_PER_TURN` rows (150 rows per
turn, the row budget a page's own turn count asks for). Where that read cannot
answer as asked - a row the file does not carry, one further from the file's
end than the cap reaches - the walk falls back to the transcript's own newest
rows, an overlap page the client already holds part of, rather than leaving
the history unreachable; a missing file reaches the empty page directly, the
fallback read having nothing to carry, and the answer IS the empty page only
when nothing the file carries answers (no file, an empty file, or a read that
failed), and what it ends is the history, not the seat. A refusal names its
own cause and carries no retry instruction.

**A turn can carry a frame the CLI did not send.** A backgrounded task's
ending reaches a transcript as a row of its own, and a row that opens no turn
itself still lands in a later turn than the call it ends whenever something
that does open one - a delivery, a peer message, a person's next prompt - sits
between the two, which happens to about a third of them. A turn holding such a
call carries the ending as a frame too, which is what lets a client that folds
one turn at a time read it. The forged frame has no `uuid`, because the row
keeps the id the CLI minted for it and a second one would disagree; the row
stays where it is, and a fold draws nothing for it, the ending being drawn on
the call's own row.

**`key` is `null` on every turn of a transcript-derived conversation, and a
client must not key by it.** The name comes from a `Result` frame, and a
transcript holds none: its reader maps `user`, `assistant` and `system` rows
and nothing else. A client that keys its rows by `key` collapses the whole
conversation into one. It is carried because a live session does name its
turns, and what a client does with it is its own business - the cursor is a
position and is the one handle that always names a turn.

**The boundary between turns is the server's where a page has one, and it is
the only part of the fold that crosses.** How a run of tool calls groups
within a turn is a drawing decision; where one turn ends and the next begins
is what the paging contract is built on. **A page carries whole turns until a
turn alone is over its byte budget**: that turn is served in pieces, newest
rows first, and the pieces meet exactly - the handle above a piece names the
row it opened at. So a page below the window's floor can carry a stretch
inside a turn (a running turn's older rows are exactly that), and so can a
piece of a turn over the budget: a page can open on a tool result whose call
sits on the page above, and a running turn is the whole of what a
late-attaching view can reach when the session never ends one.

**The cursor is a position, not an index.** Echo it back as `before` and do
not take it apart: it names the row the page it came with began at - a
message a turn opens on, or a row inside a turn a budget cut - so a cursor
can name a row no turn opens at; below the window's floor it names the row
the page stopped at by the byte that row starts at, and what either is made
of is the server's business. `null` means there is nothing above the page it
came with, and that is where a walk backwards ends.

**`document_read {session, path, reviewable}`** - one document out of a
seat's own working tree, the seat's documents root, or its project's
configured `document_roots` in `forge.toml`, for the client's viewer. The
seat's documents root is the root remembered from its launch stamp when
present - the directory its session prompt named, kept for the seat even
when a dangling symlink target appears mid-session and moves the live
derived root - and otherwise the project's live derived documents
directory when `<config_dir>` is absolute
(`<config_dir>/projects/<project key>/documents`, where `<project key>` is
the CLI's sanitized project-path directory name - the slug
`read_call_output` below spells out - not a forge.toml project key or a
`[[orgs.projects]]` name). A project's launch stamp derives its root from
the live project key. A relative `path` resolves against the seat's tree
first, then against the seat's documents root; a configured root admits an
absolute path, and also a relative spelling whose tree-joined target lands
inside it. An absolute path is admitted under the tree, the seat's
documents root or a configured root. Nothing outside the tree, the
documents root or those roots reads, however the path is spelled: a
`..` walk, an absolute path elsewhere and a symlink pointing out are each
refused BY NAME. `reviewable` is what a hand-off asked for - the hand-off's own
fact rather than the reader's, so it decides nothing about whether the
viewer offers the document's review - and a PDF asked reviewable is refused
with the reason rather than quietly dropped. The read is
bounded by the `[documents] max_size_mib` ceiling (`10` unless `forge.toml`
says otherwise), and a document over it is refused naming the size before
any bytes are read. **Every refusal is an `error` naming `document_read`,
with the sentence as its `why`** - missing, unreadable, outside the tree,
over the ceiling, a PDF handed reviewable, or a commentable kind - markdown,
text, HTML, SVG or a commentable code extension - that is not UTF-8 - and
that sentence is what a viewer draws as its own line. The answer is a
`document_read` message or that error; those are its only two.

**`answer_document_hand_off {key, id, answer}`** - answer the parked
document hand-off `id` for the seat `key` names. **The answer is the
reader's decision, never a bare done**: `answer` is
`{"approve": {"review_id": ..., "note": ...}}` or
`{"feedback": {"review_id": ..., "note": ...}}`, and `"not_now"` declines
the ask before anything opens. `review_id` is the review the document's
filing produced under the document's scope - the viewer's Approve or send
feedback, or the dock card's Approve with unsent comments - including a
retry after a refused answer even though the first press cleared the drafts;
it is `null` when no review was filed for this hand-off (no draft was
waiting, or the dock found no single scope for the comments) and no earlier
press had already filed one.
`note` is the reader's own words, `null` when they wrote none.
Approval is the one signal an agent may proceed on; feedback means the
document is revised and handed off again. A call stays parked until one
of the two is chosen, and a client that answers an ask no longer waiting
is refused by name.

**`file_content {session, path, sha}`** - one file's whole content at a
revision, for a review page's between-hunk expansion. The record's diff
carries bounded hunks, so the lines between them are what only this read
can supply: `sha` is the scope's own revision - a commit's tree for a
commit's scope - and `null` reads the seat's branch tip, the new side of
the all-changes diff. **The revision is resolved to a commit id before git
sees it**, so an option-shaped string is refused as a revision rather than
read as a flag. The read is bounded by the same `[documents] max_size_mib`
ceiling the document read is, and by the file's SIZE first (`git cat-file
-s`): a file inside the ceiling reads whole, and one over it answers the
lines the ceiling reaches, flagged `truncated`, rather than refusing.
**There is no `error` arm**: a read that could not run answers as a
`file_content` message with the `failed` state and the sentence for its
`why`, because a page draws that as the absence of a control rather than as
a broken file.

**`file_upload_begin {key, files}`** - begin one share's upload into the
seat's project inbox. `files` is one entry per file: `{name, size, mime}`,
where `size` is the bytes the client copied and `mime` is the provider's type
when it had one. The answer rides the reply: `{upload_id, paths}`, the id the
chunks name and the absolute paths the files will land at. **The whole share
is validated before anything is written** - a total past 200 MB, more than
256 files, an empty file, or a seat whose org or project cannot be a
directory name is a refusal in the core's own words and creates nothing.

**`file_upload_resume {key, upload_id}`** - continue an upload the server
still holds. The answer is `{paths, received}`, the bytes it already has per
file, so a client re-sends from those offsets. An id the server does not hold
- a restart took the registry, or the one-hour grace window passed - is
refused in words, which is what tells a client to begin again from the first
byte. **The id is bound to the seat it was begun for**: a resume or an end
naming another seat is refused exactly as an unknown id is. **And it is bound
to a connection**: a resume re-binds the upload to the connection that
reconnected, and a chunk or an end from any other connection is refused, so
the socket a drop left behind cannot write or land the upload.

**`file_upload_end {key, upload_id}`** - finish the upload. Every file is
checked against the size it declared; one that arrived short refuses the end
and leaves the upload held, so a retry can finish it. Only the connection the
upload is bound to may end it, the one that began it or last resumed it. On
success the partials are linked into place together and the reply carries
`{paths}`.

**The inbox** is
`<app-support>/inbox/<org>/<project>/<YYYYMMDD-HHMMSS>-<name>`, where
`<app-support>` is forge's machine-local app-support directory. The seat's
org and project choose the directory; the label does not, because a project's
agents share its inbox. The name is the shared file's display name sanitised
- no path, no control characters, never `.` or `..`, capped - and a collision
gets a suffix. **Files are kept until the person or the agent deletes them**:
nothing sweeps the inbox. Partials carry
`.forge-upload-<upload-id>-<file-index>.partial` - a shape only the server
makes - and are linked into place only when the upload ends, so a half-written
file never appears as a shared one, one share's partial cannot collide with
another's, and a landed file whose display name ends in `.partial` is never
swept as half an upload; a dropped upload's entry and partials are kept for
one hour and then swept, and a resume past that window starts over.

**Two sets of bounds.** One share carries at most 200 MB over 256 files, and its
declared sizes are added with checked arithmetic so a wrapped sum cannot slip
past the wall. The process holds at most eight live uploads, 1,024 live partial
files and 1 GiB of declared bytes at once, refused at begin; a partial's handle
is opened on that file's first chunk rather than at begin, so a share of many
small files does not spend the descriptor budget. **Begins are paced to one a
second across the process**, because every landed file is permanent and the
live caps bound one moment rather than a rate. A restart loses the registry,
so the sweep also takes the `.forge-upload-<upload-id>-<file-index>.partial`
files it orphaned by their age on disk.

**Binary messages are frames, and a frame's first byte says which kind.** A
client that captures sends one dictation frame per 20 ms of speech:

| bytes | field   | value                                                                       |
| ----- | ------- | --------------------------------------------------------------------------- |
| 1     | kind    | `0` = dictation; `1` = browser frame; `2` = browser audio; `4` = terminal output; `5` = terminal input; `6` = file chunk |
| rest  | samples | i16 little-endian, mono, 16 kHz (kind `0`)                                  |

**A terminal output frame (kind `4`) is the server's**: a little-endian `u16`
terminal id, a `u32` sequence, then the shell's own bytes. The sequence is
per terminal and monotonic; a gap means the viewer fell behind and the server
sends that attachment a fresh screen rather than replaying the bytes. **A
resume after a pause is answered the same way** - the frames it missed are
not replayed.
**A terminal input frame (kind `5`) is a client's**: the same id and then the
keystrokes. Both are refused from the wrong direction, as a browser frame is.

**A file chunk (kind `6`) is a client's**: a little-endian `u64` upload id, a
`u16` file index, a `u32` offset, then the bytes, up to 64 KiB of payload -
a bound of its own rather than the dictation frame's 16 KiB.

| bytes | field   | value                                             |
| ----- | ------- | ------------------------------------------------- |
| 1     | kind    | `6` = file chunk                                  |
| 8     | upload  | the upload's id, little-endian u64                |
| 2     | file    | the file's index in the share, little-endian u16  |
| 4     | offset  | where the bytes belong, little-endian u32         |
| rest  | bytes   | the file's own bytes, up to 64 KiB                |

**The offset is what makes a retry safe.** A chunk whose offset is behind the
bytes the server already holds is a duplicate and is ignored; one ahead of
them is a gap and is refused, because the socket is ordered. The server
writes at the offset it expects and checks the bytes against the size the
upload declared, so a client's word about a file is never taken for the
file.

A dictation frame carries no seat. It addresses the take its own CONNECTION
started: one connection streams one take at a time and its messages are
ordered, so a frame can only arrive between its own take's start and its
stop. A frame this server cannot decode - a short header, an unknown kind, a
payload past 16 KiB - or one that arrives with no take to hold it is dropped
with a debug record and no answer, because a take's audio has no reply
channel and the take's own outcome is what a reader sees either way.

**`1` is a browser frame, and only the server sends one.** A viewer's
frames are relayed exactly as the host encoded them:

| bytes | field | value                                                 |
| ----- | ----- | ----------------------------------------------------- |
| 1     | kind  | `1` = browser frame                                   |
| 2     | profile | the profile's wire id, little-endian u16            |
| 2     | tab   | the tab's number, little-endian u16                   |
| 4     | seq   | monotonic per tab, little-endian u32                  |
| 2     | width | device pixels, little-endian u16                      |
| 2     | height | device pixels, little-endian u16                     |
| 1     | format | `1` = WebP                                           |
| 1     | key   | `1` = full quality (a surface's first frame, a resize, an attach) |
| 2     | page width | the page's own viewport width, little-endian u16 |
| 2     | page height | the page's own viewport height, little-endian u16 |
| rest  | bytes | the encoded pixels, untouched by the server           |

**The page's viewport crosses beside the frame's pixels**, because that is
the space a gesture is sent in: a picture letterboxed in a surface of another
shape, or painted at another raster, still puts a press on the pixel it
shows.

**The server never re-encodes a frame.** The host encodes once and the
bytes reach every viewer as they left it. A viewer that falls behind is
served the newest frame rather than a queue, and a stale frame is only ever
superseded by a newer one for the same tab. A browser frame arriving from a
client is refused: the host is the only encoder.

**`2` is the page's own sound, and only the server sends one.** A page the
browser host is playing crosses the wire as interleaved PCM, so a person at a
client hears it from their own device rather than the server's:

| bytes | field | value                                                 |
| ----- | ----- | ----------------------------------------------------- |
| 1     | kind  | `2` = browser audio                                   |
| 2     | profile | the profile's wire id, little-endian u16            |
| 2     | tab   | the tab's number, little-endian u16                   |
| 4     | seq   | monotonic per tab, little-endian u32                  |
| 4     | rate  | samples a second, little-endian u32                   |
| 1     | channels | interleaved channels                               |
| rest  | samples | i16 little-endian, interleaved                        |

**One profile's audio carries every tab's sound, and a viewer hears only the
tab it is showing.** The viewed tab's packets go to its controller alone: a
watcher is looking at the page, not driving its sound. A packet that arrives
after the player has fallen behind is dropped rather than queued, so the sound
stays beside the picture.

**`3` is one compressed JSON frame, and only the server sends one.** A
connection that dialled its socket URL with `deflate=1` declared that it can
inflate one; from then on a `ServerMessage` body of 64 KiB or more crosses
gzipped behind the tag, and a smaller frame is the text frame it has always
been, byte for byte. The declaration is made at the upgrade, and a server
that predates the kind ignores a query it does not read - so a client that
never asked never meets a frame it cannot read.

| bytes | field | value                                                 |
| ----- | ----- | ----------------------------------------------------- |
| 1     | kind  | `3` = one gzipped `ServerMessage`                     |
| rest  | body  | gzip of the frame's JSON text                         |

**Order is the socket's.** The page inflates the frame in its own read path
before the frames behind it are delivered, so a compressed snapshot and the
updates that follow it keep the sequence the server wrote.

**A binary frame from a client is audio, a terminal's keystrokes or a file
chunk, or it is not a frame this server takes.** The browser frames and the
page's sound are the server's alone, so one arriving from a client is refused
by its kind tag; nothing is waiting on it and no ask is failed by it. A
refused frame is answered by nothing - a binary frame has no reply channel -
so the debug record is what makes it legible. **A refused file chunk is the
same**: an unknown upload, a gap or bytes past the declared size writes a
debug record, and the upload's own end reply is what the client acts on.

**`dictate_stream {key, options, surface}`** - begin a take the CLIENT
captures. The connection that sends it feeds the audio as the binary frames
above, so nothing is opened on the server; the take registers as the message
is dispatched, so the frame that follows on the same ordered connection
always finds it. `options` is the axes that client's panel was showing, and
`surface` names the page whose own capture began the take (`composer`,
`review`, `files`, `doc`, `share`, `board`, `terminal`), so the record can
say which page's box the landed words belong to: every reader of the seat
sees the record's notice, and another page places nothing. A server-side take
records from forge's machine, and its axes are the session's stored
overrides.

**A take belongs to the connection that started it.** Every take frame
about it - `dictate_started`, `dictate_level`, `dictate_transcribing`,
`dictate_progress` and `dictate_ended`, the start, the levels, the phases
and the end - goes back to that connection alone: no other subscriber to
the seat draws its meter, its phases or its words, and the seat's record
carries no take at all. A second
`dictate_stream` for a seat whose take is live is refused with a sentence
naming the reason, and only the refused connection hears it. A connection
that goes away drops a take still CAPTURING - its audio feed went with the
connection, so nothing more is transcribed. A take already SUBMITTED is left
to land: the seat keeps its words until they are sent, and the record
re-hands them (`carried: true`) to the page that comes back - a reload, a
phone that resumed, a reconnect. A submitted take does not hold the seat
once it is finishing, so a reconnected connection starts the next take at
once. What does land sits in the box that began
the take while the page that holds it is there. On the review, files,
document and share pages a re-hand for a box the page no longer holds is
dropped rather than placed in another box; the composer is the exception,
and re-places its own carried landing after a remount. **The landing proof
is spent by a send.** The composer keeps the seat's landed take number -
the take's `generation`, which every take frame for that take and
the record's notice carry, and which an older server omits - in its own
storage (the webview's, on the app): one entry per seat for the landing
it has taken, and a separate one for a take still in flight, so a later
take cannot displace an earlier landing's unsent proof. Both are tagged
with the server run they were written for - the `boot_id` the home read
names - because a restart starts the generations at 1 again. The number
is the proof: the record re-hands the seat's words to every reader, and
the number is what tells this client's own re-hand from another client's
on the same surface. The client's proof
is spent when the box that took the words - the composer's draft, the
dock's words row (the takeover's line while a takeover is up) or the
send-back field - carries them out: by a prompt whose frame leaves (a
command the core answers itself draws no prompt row, so the client keeps
the proof), or by an answer once the core drops the answered prompt from
the record, so a refused answer keeps it. The seat's record follows its own rule: a person's prompt
clears the landed notice once the server has applied it to the record,
while an answer clears it only when the answer's words are exactly the
take's - which is why the client's proof, not the record, is the guard
for a longer answer. A page rebuilt mid-transcription places the
in-flight take's words, and a page rebuilt after a landing but before any
send re-places through the landed one. A
proof written by a build that did not spend it re-places on each page
load until a send spends it; a tagged proof also stops matching when the
server run changes, while a bare value from before the tag is adopted
for one release. A wire that carries no take number has no proof, and its
re-hand places as it always did.
Pressing enter in the composer's draft or on a takeover's line sends the
words as an ordinary prompt every view then sees.

**`voice_mode {key, on, explicit}`** - a client turns voice on or off for the
seat it is showing. It is that connection's own switch, not the seat's: two
clients can watch one seat and only one of them be listening. The transport
stamps the connection on it, so the listener set counts connections; the seat
answers with a `voice_mode_state` carrying the count, to every subscriber
of that seat. The first client in puts a note into the session, so the
agent is told once that the person is listening and to send each update's
substance through `voice__say` in a live-conversation register.
The last client out tells the agent the person stopped and that it may stop
speaking when the off is `explicit`, the reader's own switch, and when the
connection that held it goes away: a closed client or a dropped socket
empties the seat's listener set too, so the same note fires. A client
that moves to another seat sends `explicit: false` and keeps its intent, so
the seat pauses without toggling the agent and a return reconnects. The note
rides a `[Voice]` envelope, so the transcript draws it as a delivery row
rather than as the reader's turn.

**`voice_audio {key, seq, sample_rate, pcm}`** - one rendered clip of the
seat's speech, mono 16-bit samples at `sample_rate`. Clips arrive in `seq`
order, numbered per seat in render order; the inner `seq` orders the clips
only, and the update carrying a clip rides the seat's stream unnumbered
(`seq: null`, `span: 1`). The forged delivery turn (`chat_appended`,
`seq: null`, `span: 0`) is unnumbered on the seat's stream, and the five
take frames are unnumbered too, on
the connection's `dictate` subject rather than the seat's; `dictate_overrides`
is numbered like any other seat frame. Every connection
subscribed to that seat receives the clips, and a client plays them only
while its own voice is on. **`voice_mode_state {key, listeners}`** carries how many clients
have voice on for that seat, so a control shows the room rather than only
itself.

**`command {command, reply_to?}`** - any of the core's own commands, as
the core's own enum. `reply_to` is absent or `null` on most of them, and
the two mean the same thing - a `null` is what the field is if a client
writes it at all - because the command is fire-and-forget: its effect
arrives through the subscription, which is why a client subscribes before
it acts.

**`reply_to` is required on exactly thirteen of them**: a thread spawn, a
despawn, the three review writes, the five biometric and vault commands - a
`biometric_release`, a `biometric_enrol`, a refresh token rotation's
update-only `biometric_rewrite`, `vault_enrolment_material` and
`vault_unlock` - and the three file uploads. Their outcome rides the reply and no update carries it,
so a client that omitted `reply_to` would not be declining a reply - it
would be declining to learn whether the work happened. **The vault enrolment
commands are scoped to one connection's person-present unlock grant**
(described in [the vault enrolment section](#vault-enrolment)): `vault_enrolment_material`
answers `VaultReleased` only on a connection that proved a person-present
unlock (the master password verified at the vault server, or released
material matched against the session's own refresh token and user key),
else `null` (a locked session, no `[vault]` configured, an ungranted
connection, or an unlocked session holding no refresh token); the gate
covers `biometric_enrol` when the purpose is `vault` and the fire-and-forget
`biometric_revoke` when the purpose is `vault` or omitted (whole-device),
each refusing without the grant with the two sentences [the vault enrolment
section](#vault-enrolment) quotes; an enrolment or revoke for another
purpose is ungated and neither needs nor spends a grant; one successful
vault-purpose enrol consumes the grant; every grant is bound to the session
instance its unlock proved, the session lock generation it proved there and
a workspace epoch (a counter bumped whenever every grant is cleared): every
lock of the session - a manual lock, the idle timeout, a token-refresh or
key-decryption failure - invalidates earlier grants through its generation,
and an unlock proof in flight across a clear is refused; an explicit lock, a
config reload that rebuilds the `[vault]` session, a revoke that removes a
vault purpose of an enrolment the connection claimed, released or enrolled,
and a connection close also clear grants, while an unrelated reload that
reuses the session does not; and `vault_unlock`
verifies the password even when the session is already unlocked and matches
released material against the session's own material when unlocked.

**Both mismatches are refused, with a sentence naming the field**, and
refused before the command runs: a required field left off, and a
`reply_to` set on a command that has no reply to send. The second matters
for the same reason the first does - a client that set it is waiting on a
channel nothing will ever come down.

**Each of the thirteen answers with its own type**: a spawn with a
thread-spawn reply, a despawn with a despawn result, the review writes with a
`bool` and a review set, `biometric_release` with the released blob or
`null`, `biometric_enrol` with a `bool` (`true` when the blob was stored; a
store failure is a refusal body), `biometric_rewrite` with a `bool` (`true`
when the blob was replaced, `false` when the id or purpose is gone; a store
failure is a refusal body), `vault_enrolment_material` with `VaultReleased`
or `null`, `vault_unlock` with `VaultUnlockOutcome` (`unlocked`, or `refused`
with a reason), and the three uploads with their begin, resume and end
answers. One channel cannot carry thirteen different answers, so the reply
type follows the command. A refusal arrives in that same reply, as the body
of the answer rather than as an `error` - which is what the thirteen are for.
A command that is _not_ one of the thirteen refuses as an `error` like
anything else the core declines, whether or not a reply was asked for.

**`read_call_output` answers a call's own output**: the newest lines of
the file the CLI streamed the task's output to, or a named reason there
is none. **It answers while the task still runs as well as after it
ends.** Until the ending frame arrives the path is composed at
`<base>/claude-<uid>/<slug>/<session-id>/tasks/<task-id>.output`: `base`
is the realpath of the `CLAUDE_CODE_TMPDIR` the CLI child runs with, else
`/tmp`; `<uid>` is the server process's own user id; `<session-id>` and
`<task-id>` come from the `task_started` frame for the call (its
`session_id` and `task_id` fields; the call is matched by `tool_use_id`);
and `<slug>` is the sessions catalog's slug for the working directory the
seat's CLI child runs in (the project root, or a thread's worktree) - the
realpath of that directory, or the path as written when it cannot be
resolved, NFC-normalized, with every character that is not an ASCII
letter or digit replaced by `-`, and a sanitized form over 200 characters
truncated to 200 characters and suffixed `-<hash>`. That is the same slug
the sessions catalog uses under `<config_dir>/projects/`, and it follows
the same sanitizing formula as the `<project key>` the derived documents
directory uses; it equals that key only when the seat's cwd is the project
root, because a thread's worktree has a slug of its own while the derived
documents directory keys on the configured project path. The file is
there from launch, so a read taken between the launch and the command's
first line comes back as an empty tail rather than as a path the read
could not find. A composed path with no file there answers no-path; once
the task ends, the path its `task_notification` ending frame carries in
`output_file` is the one the read uses, and a file that has gone since
answers file-gone. **A running row watches instead of polling.**
`call_output_watch {session, call_id, watch}` starts or stops a tail watch on
the connection, with no reply; `call_id` is the call's `tool_use_id` - the id
`read_call_output` takes and the task's `task_started` and
`task_notification` frames carry. `watch: true` is accepted only once the
seat's current subscription has written its first snapshot on this connection
(its stream seeded, until the subscription's last release) - not while the
subscribe is queued, encoding its first answer, or waiting in the settling
wait; a watch naming a seat whose current subscription has not written its
first snapshot is silently ignored - the server logs
`call_output_watch_unwatched` and sends nothing. An accepted `watch: true`
pushes the current tail promptly (or no-path while the file has not appeared),
then each change, then one final tail when the call's ending frame is folded,
and stops; a repeated `watch: true` for a live watch adds nothing. A
connection holds at most 32 watches: a watch past the cap is silently ignored
with `call_output_watch_capped`, and `watch: false` stops a watch while an
unknown key is a no-op. The pushes are `update` frames carrying `call_output`
with `seq: null` and `span: 1`. The watch is connection-scoped - a new
connection starts with none - and `read_call_output` stays for a row opened
on an already-settled call. Nothing is parsed out of prose on either side.

**`dispatch {conversation, dispatch, before, turns}`** - one dispatch's own
transcript, read on demand for an open agent row. A dispatch is one sub-agent
run; `dispatch` is the `Task`/`Agent` call's tool-use id, matched against
sidecar meta `toolUseId` values and never a path. `before` is the `u:<uuid>`
cursor a `dispatch_page` answered with, or null for the newest page; `turns`
is a turn count - the same turns the session's own `more` walk asks with -
clamped to 1..=20 like `more`'s: it sizes the sidecar row read to
`turns * 150` rows (150 rows per turn), and both the store page and the
sidecar page are cut under `[server] more_page_cap_kb`. The answer is a
`dispatch_page`: the retained per-seat dispatch store first, then the
dispatch's sidecar off disk on a cold seat or an older dispatch page past
what the store retained. The store keeps, as a dispatch's own frames, its
`Task`/`Agent` call frame - the dispatch's witness, recorded when the call
frame crossed the stream - and at most the newest own task lifecycle frames
(`task_started` and `task_notification` per kind, repeated `task_progress`
coalesced to the newest or dropped), count- and byte-capped inside the
dispatch and seat caps (64 MiB per seat, 64 MiB per dispatch and 4,000
frames) and the total budget (the `conversation_memory_budget_bytes` row in
[configuration](./configuration.md)); within the dispatch entry being
trimmed, a trim drops the oldest parented frames first (marking coverage
trimmed so a read past the store's oldest frame falls through to the
sidecar), then the oldest non-witness own frames once no parented frame is
left (keeping the newest), and never the call frame: the sidecar can serve
the parented frames again, while the task lifecycle own frames exist only in
the store. Over the seat's byte cap the store trims the droppable dispatch
entry holding the most charged bytes, a frame at a time. When the seat's
store is
still over its byte cap with only call-frame-only entries left, the store
evicts those entries whole (heaviest first), subtracting their charge from
the store and the total budget, and a later read falls through to the
sidecar; the call frame of a kept entry is never dropped. A store entry that
never recorded the call frame resolves it through the same call-frame read
whose frame the sidecar path prepends - the main transcript's call row, else
the parent chain's sidecar rows for a nested dispatch - and falls through to
the sidecar only when that read finds none; one that trimmed its oldest
frames is not complete either. A read that reaches the oldest frame of an
incomplete entry
(unwitnessed or trimmed) falls through to the sidecar rather than ending the
older-page walk, while a complete store answers `empty` at its start. The
sidecar is the sub-agent's own transcript beside the session transcript,
each body named by a meta (`.meta.json`) whose
`toolUseId` links it to the dispatch and whose `parentAgentId` links a nested
agent. A sidecar read prepends the dispatch's own call frame alone, when the
main transcript carries it - a nested dispatch whose call frame is not in the
main transcript resolves it from the parent chain's sidecar rows - and a
cursor it cannot resolve serves its newest rows instead, the page's identity
join - matching a frame by its top-level `uuid`, or by its serialised shape
where it has none - carrying the overlap once. The sidecar read spends one
aggregate 8 MiB byte budget across every selected sidecar body of the
dispatch's tree; every selected body must be given its full first read window
(its newest 1 MiB, or the whole body when smaller) up front, or the read
refuses and the page answers `unavailable` rather than a partial tree. Growth
of the loaded windows stops when the budget is spent: once every nested
sidecar's rows are placed and every selected body with unread bytes holds a
loaded row, a tree whose first windows fit but whose bodies exceed the budget
serves pages cut under the page budget, each carrying a cursor, until the
pagination reaches an unread window that cannot be loaded, where the page
answers `unavailable`; a tree that cannot place a nested sidecar's rows while
another selected body still holds unread bytes, or grow a body with no loaded
row, within the budget answers `unavailable` before any page; a nested
sidecar that no loaded row names is emitted after the root sidecars once
every other selected body has reached its start and its own body has
reached its start or holds a loaded row, its own unread rows remaining a
frontier, and it stays there once every body is read. Every selected
sidecar body is a body whose `.meta.json` `toolUseId` names the dispatch (a
root sidecar), or a descendant of one through `parentAgentId` (a nested
sidecar). **A nested sidecar's rows are placed after the row naming its
dispatch** - directly after it when the row names one, otherwise in that
row's tool-use order (a second child of the same row follows the first
child's block); a nested sidecar no loaded row names yet is unplaced until
growth reaches its naming row, and one that no loaded row names is emitted
after the root sidecars once every other selected body has reached its
start and its own body has reached its start or holds a loaded row, its
own unread rows remaining a frontier, and it stays there once every body
is read. A body's read window doubles from 1 MiB up to a maximum of
64 MiB. A body's
frontier is the row in the combined dispatch timeline where its loaded rows
meet its unread older rows, and a page never spans a frontier - the read
never steps past a frontier into its unread older rows; a page's top boundary
is the row it stops before: its `before` row when that row resolves, or the
newest end when `before` is absent or cannot be resolved; and a row is
cursor-bearing when the fold keeps it and its uuid fits the `u:<uuid>` cursor. The page
carries the dispatch's own frames first - the `Task`/`Agent` call frame and the
own task lifecycle frames the store kept - then the page slice of its parented
frames; the own frames count against the page budget and sit outside the cursor
and cut arithmetic. A call and its tool result stay on the same page - when the
oldest served frame is a result whose call is not on the page, the cut steps
back up to 8 frames past the budget to reach the call, which may exceed the
budget, and a call further than 8 frames back leaves the result served alone.
A `frames` page carries at least one frame; `empty` means the answer carries
no frames at all - a dispatch the server knows with none yet (a sidecar meta
exists for it with no frames; a store entry with no frames is treated as
absent and falls through) or an older-page ask that reached the start of what
the store or sidecar kept - and `unavailable` answers a dispatch that could
not be read: an unknown dispatch (neither a store entry nor a sidecar meta
knows it), a store entry the page cannot serve (unwitnessed with no call row,
trimmed, or behind the boundary) whose sidecar meta is absent, a sidecar tree
whose selected bodies cannot each be given a first read window under the
sidecar read's aggregate 8 MiB byte budget, a sidecar tree the sidecar read
cannot grow before serving: a nested sidecar's rows unplaced while another
selected body holds unread bytes, or a body with unread bytes holding no
loaded row, and the budget is spent or a window reached its cap, a page
whose top boundary reaches an unread frontier that cannot grow, older rows
remaining with no cursor-bearing row reachable without stepping past a frontier
into its unread older rows within the loaded windows and the aggregate byte
budget, an unreadable sidecar, a malformed id or cursor, or a read that
did not finish. A seat forge holds
no session for answers an `error` naming `dispatch`. **A page read and a
watch see one boundary.** The client registers the watch
(`watch_dispatch {watch: true}`) before it asks for the page, on opening the
row and on reconnect. The page's
boundary is the seat stream position - the newest numbered seat frame -
recorded when the server registers the watch when a watch for that dispatch
is held, else where the stream stood when the ask arrived; the read waits,
bounded (250 ms), for the server's frame fold (its in-order handling of the
seat's frames) to consume the seat's frames up to that boundary, so a frame
minted before it is either in the page or has already arrived as a
`dispatch_frame`. The store page is served only when the fold has consumed to
the boundary at snapshot time; with no copy held yet, a store rebuilding
(after a restart, an eviction, a reseed, or a copy that fell behind its
window), or the fold behind the boundary - the bounded wait expired before it
reached - the read falls through to the sidecar rather than serving the store
as a complete page.

**`watch_dispatch {conversation, dispatch, watch}`** starts or stops tailing
that dispatch's new frames on this connection, with no reply: set semantics
per `(connection, seat, dispatch)`, at most 32 watches, an invalid watch - a
malformed dispatch id or a seat forge holds no session for - or an over-cap
watch ignored, and a seat's last subscription release or the connection
closing clears its entries. A watched dispatch's new frames - its own task
lifecycle frames minted live and its parented frames - arrive as
`dispatch_frame`, capped like any live frame. The seat stream still carries
the own frames as main chat rows and the parented ones as `dispatch_elided`
placeholders.

## What a client receives

- **`pong`** - the answer to a `ping`, with no fields. It is the client's
  proof that the link carries frames in both directions, and a client draws
  nothing of it.
- **`snapshot {subject, version, data, ask}` or `{subject, version, data, push}`** - a subject in
  full, with the number the record is at. **Exactly one of `ask` and `push`
  is present**: `ask` answers a `subscribe` and is the id the subscribe
  carried; `push` is `"session"` (a sessionless subscription's session came
  up) or `"replacement"` (a numbered `connected` or `session_replaced` frame
  crossed a watched seat). A pushed record answers no ask and consumes no ask
  mark, seeds the subject's patch base at its `version`, and is adopted as
  the server's current full record for the live subscription; an `ask`-bearing
  answer still matches its ask by id. **A replacement push is ordered after
  the seal it answers and before later non-seal numbered frames for that
  seat**: the numbered `connected` or `session_replaced` frame crosses first,
  the pushed record follows once it encodes, and later non-seal numbered
  frames for the seat wait behind it. A later `connected` or
  `session_replaced` seal aborts the encode, and the one restarted push
  follows it. **Every numbered `connected` or `session_replaced` seal delivered
  to a page on a watched seat is followed by a pushed record**: the connection
  tracks, per seat it owes pushes for, the latest seal epoch it has handled,
  pruning that epoch when the seat's last watch is released, and a seal at that
  epoch delivers and owes a push
  of its own even when it repeats an earlier one, while a seal naming a
  strictly older epoch - heard or replayed - is dropped, frame and push alike,
  because a newer seal already superseded it. **A replayed numbered seal naming
  a seat no longer owed a push is also dropped, frame and push alike: no seal
  crosses without its push behind it.** A subscribe read in flight replays its
  captured frames and answers, then the push follows; `spawning` never pushes, and only
  a seat the connection watches (an answered subscription, a read in flight or
  a sessionless watch) is pushed to. **Triggers coalesce only while a push is
  owed, and a seal during an encode restarts it**: a repeated trigger while a
  push is owed and not yet encoding adds nothing, while a numbered seal
  arriving while a push is encoding - the same occupant or a different one -
  aborts that encode, replays what it held (the seal among them), and encodes
  the latest occupant once, so the pushed record follows the latest seal. **A
  push's record `header.seq` is taken from the seat's next-seq counter on the
  connection loop when the push starts**, in the epoch of the seal it follows:
  numbered frames the seat emits while the push encodes are held behind the
  push and delivered after the pushed record - a server-side ordering, not a
  client replay - each carrying a `seq` at or above the pushed record's
  `header.seq`. **A momentary update in the push window is preserved
  client-side and drawn on the pushed record**: an update outside
  `RECORD_BACKED` that arrives while the push is in flight is held and
  applied over the pushed record rather than dropped when the push lands. **A
  push that cannot finish inside its 240-second bound is an `error`**, not a
  snapshot: `what: "snapshot_push"`, `seat` naming the seat, `why`, and no
  `ask`, and the subscription keeps watching. **A push whose session vanished
  before its record encoded answers the same `snapshot_push` error** - naming
  the seat rather than a pushed record, so the page clears its wait and
  re-asks - whenever an answered subscription or a read in flight awaits that
  record, whatever the push's `push` marker (`replacement` or `session`). Only
  a purely sessionless watch, with no answered subscription or read in flight,
  stays silent while it waits for the next appearance. **A push abandoned at
  its bound, failed to encode or cancelled commits no stream base and clears
  no sessionless watch**: the base stays where the client last saw it, and a
  `session` watch keeps waiting for the next appearance. **A push clears a
  prior refusal on the seat** (the page replaces the record and its refused
  state), and a push never triggers the missed-range replay.
- **`patch {subject, version, data}`** - one subject's change, as the
  record type's own patch: **an absent field means unchanged**, a present
  `null` clears an optional value, and a list field crosses as `set` or
  `removed` entries addressed by id (`{"op": "set", "id": …, "record": …}`
  and `{"op": "removed", "id": …}`). A home project patch entry's `id` is
  `{"org": …, "name": …}` (the partial record it carries may state
  neither; match the held entry by that identity, not the record).
  **A home `projects` `set` entry's
  `record` is a partial record of only the fields that moved** (`project`,
  `work`, `would_bind`, `chip`): merge it over the entry the client already
  holds rather than replacing the entry with it - an absent key means
  unchanged, a present `null` clears `chip`, a project the client's list
  does not hold arrives whole, and the home's `agents` and `fleet` entries
  still cross whole. `version` is the next number of the
  subject's stream; a client applies it only as exactly one past the version
  its store holds. **A patch that lands before the subject's first answer is
  held with the store and that answer seeds it**; any other number out of
  sequence is a gap answered by one whole read, and a patch for a subject the
  client never subscribed has no store to apply into and is reported with its
  payload rather than answered. **A seat's patch
  carries no `version` and only the fields its frames do not**: `composer`
  (the resolved composer, where `machine_turn`'s abort says only "not a
  handoff"), `reviews` (the branch's review rows), `tree_reviews` (the
  seat-tree rows the files page draws) and `resume_sessions` (`/resume`'s
  list). `diff` is not a patch
  field: the review page's own read (`review: true`) is the only answer that
  carries it. The server watches the four slices' movers and answers with
  this patch - a machine turn's change, and a landed take's words (the
  landing frame reaches only the connection that dictated, so the patch is
  how every other reader hears them), for the composer; a review turn's
  tally and a review write for the review rows; the branch layer and the
  working tree moving for the review rows' placements and excerpts (branch
  and tree); another NON-THREAD session's connect and first turn in the same
  tree, and the boot catalog landing, for an ORCHESTRATOR seat's `/resume`
  list (a thread's is its own directory, which only its own occupant
  changes) - so each of those moves reaches the page as this patch rather
  than as a whole read. One boundary: outside a git repository nothing
  announces a tree move, so a tree placement there waits for the page's own
  next read. **A patch re-read carries no `diff` and checks no base**, so no
  `base`/`base_error` pair rides a patch; the review page's own read is
  where the diff and its checked base come from. A seat's stream is numbered
  by its own frames (`update.seq`), and the fields those frames draw -
  `conversation` above all - are never re-sent in a patch. An unchanged
  subject sends nothing; no periodic patch, beat or re-send exists.
- **`update {update, seq, span}`** - one `SessionUpdate`, for whichever
  subjects the client is subscribed to. The subject decides, and a home
  subscription has **two** arms rather than one: an update a home row draws
  something of, and an update belonging to no seat at all. The service
  status arrives only through the second. Read that arm as absent and a
  page keeps what it read at subscribe for the life of the connection.
  **`reviews_changed` is withheld from the home even though it names no
  seat**: it states the `(project, branch)` a review write moved, and its
  reader is the seat record that draws those rows, so a home subscriber
  never hears it. Every other slot-less update is delivered as the
  arm above says. The account pool is a home field as well, and its
  announcement is also a fleet redraw, so it arrives through the first arm
  too; **the frame carries the pool's own state**, and a move in the loading
  rows, the settled flag, the listener, a probe failure or the selection
  signal - `at_cap` and `cooling` on each pool row - reaches the page in the
  home's patch as well, because the server re-derives each project row's
  `would_bind` and chip from it; a project row that moves there crosses only
  its moved fields, not the entry whole. A card left at `0 ready, probing`
  looks like a slow probe rather than like a page that stopped listening,
  which is why the frame carries the state rather than staying a bare
  wake-up.

  **An update is news, not an instruction to read.** The frame still crosses
  whenever the CLI or the core emitted one, but the subscription's own
  subject moves by `patch`; nothing on this wire asks a client to re-read a
  subject it holds.

  **`seq` and `span` are the frame's place in its seat's own sequence.**
  Every numbered frame the workspace emits for a seat is numbered on that
  seat's counter (the unsequenced seat-bearing frames the workspace fanout
  emits are the `voice_audio` clip and the five take frames -
  `dictate_started`, `dictate_level`, `dictate_transcribing`,
  `dictate_progress` and `dictate_ended` - and the connection-built frames
  named below are unsequenced too), and the number is what lets a
  client see what it missed: a client that reads 5 and then 7 knows exactly
  one frame went missing and asks for it (`seat_range`), where a snapshot's
  `header.seq` says where a fresh reader joins. `seq` is the number the
  frame's OLDEST update was minted under and `span` how many of the seat's
  numbers it stands for - 1 for a frame that is one update, and n for a run
  of token appends the batch folded into the one frame they draw as. **`seq`
  is `null` for a frame belonging to no seat, for a take frame, for a
  `voice_audio` clip, and for the forged delivery turn (`chat_appended`,
  `seq: null`, `span: 0`).** The take family rides the connection's
  `dictate` subject and is never numbered on the seat it names.
  `dictate_overrides` is not a take frame: it names a seat, rides that
  seat's subject, carries a seat `seq` and can be ringed.
  `dictate_availability` and `dictate_models_changed` name no seat, ride
  `dictate_models` and are unnumbered for that reason. A
  `voice_audio` clip rides the seat's own subject, but its order is its own
  inner clip `seq` rather than the seat's counter: its update crosses with
  `seq: null` and `span: 1`, consumes no seat number and never enters the
  seat's own window. `span` is 0 only on the turn the batch forges from a
  delivery-failure notice, a frame with no number, and 1 everywhere else.
  Both fields are missing from a server older than them, which leaves a
  client with the frames alone.
  `seq` alone is `null` on a seat's frame the server answers out of band
  rather than emitting into the stream: the `read_call_output` answer
  (`call_output`) carries its seat, `seq: null` and `span: 1`, because it
  stands nowhere in the sequence.

  **A parented `chat_appended` is elided for every client path.** The chat
  copy, pages, snapshot and settled deltas hold main-thread frames only; a
  parented frame crosses a seat subscriber as the numbered
  `dispatch_elided {key}` placeholder (the same `seq` and `span`, no content,
  no chat row), while a connection watching that dispatch also receives the
  real frame as a `dispatch_frame`. A parented frame draws no home or board
  row either.
- **`page {conversation, turns, cursor}`** - in answer to `more`. A fired
  prompt's row in `turns` carries its own `cron` block, as the session
  snapshot's rows do.
- **`dispatch_page {conversation, dispatch, messages, cursor, state}`** - in
  answer to a `dispatch`: the dispatch's own frames first (the `Task`/`Agent`
  call frame and the own task lifecycle frames the store kept, counted
  against the page budget), then the page slice of its parented frames,
  oldest first within the page, the `u:<uuid>` cursor for the page above
  when older frames exist, and the state the read found - `frames` when
  messages are carried, `empty` when the answer carries no frames - a
  dispatch the server knows with none yet (a sidecar meta exists for it with
  no frames; a store entry with no frames is treated as absent and falls
  through) or an older-page ask that reached the start of what the store or
  sidecar kept - and `unavailable` when it could not be read: an unknown
  dispatch (neither a store entry nor a sidecar meta knows it), a store entry
  the page cannot serve (unwitnessed with no call row, trimmed, or behind the
  boundary) whose sidecar meta is absent, a sidecar tree whose selected bodies
  cannot each be given a first read window under the sidecar read's aggregate
  8 MiB byte budget, a sidecar tree the sidecar read cannot grow before
  serving: a nested sidecar's rows unplaced while another selected body
  holds unread bytes, or a body with unread bytes holding no loaded row, and
  the budget is spent or a window reached its cap, a page whose top boundary
  reaches an unread frontier that cannot grow, older rows remaining with no
  cursor-bearing row reachable without stepping past a frontier into its
  unread older rows within the loaded windows and the aggregate byte budget,
  an unreadable sidecar, a malformed id or cursor, or a read that did not finish.
- **`dispatch_frame {conversation, dispatch, msg}`** - one new frame of an
  open, watched dispatch, pushed to the connection that watches it and no
  other; the frame is the dispatch's own task lifecycle frame minted live or
  one of its parented frames, and `msg` is one of the CLI's frames, capped
  like any live frame's record.
- **`settled_turns {slot, turns, seq, reread}`** - the turns a turn end
  settled, pushed right after the `update` tagged `turn_complete` or
  `turn_cancelled` for the same seat, to a connection subscribed to that
  seat. A turn end covers the rows added since the previous turn end in the
  server-held conversation. **The delta follows only when those rows settled
  at least one rendered turn**: a turn end with nothing new sends none, and
  none is sent for a stale epoch. Every frame carries `seq`, the seat seq of
  the turn-end update it follows, and `reread` is `false` on a delta.
  `reread: true` with `turns` empty is the explicit cue when the server could
  not build the turn end's settled rows (it holds no current conversation for
  the seat, or the build failed); the client answers it with exactly one
  newest-page `more` (the whole re-read allowed when the server says the
  client lost data). A subscribe snapshot may
  cross before the delta for the same turn end; clients must not wait for one.
  The server's own fold of those turns, built as a page's are (same fold,
  pruning, caps and byte budget) and with no cursor: it replaces the
  newest-page `more` a turn end used to ask for. `more` remains for history
  paging - the below-floor walk of a tail window, and the retry a refused
  conversation's control or its seat return sends: the floor cursor (a
  zero-turn window above a floor, or a rows window that took on an empty
  newest tail's floor cursor and still owes its below-floor read) or the
  refused older cursor when the refused read was older - and the newest-page
  reads that recover or repair the column: the reconnect's missed read (a
  newest-page read except on a floor-waiting seat or one whose taken-on floor
  cursor still owes its below-floor read, where it is a below-floor read with
  the floor cursor), a deferred ask for a hidden seat (the floor cursor while
  a floor-waiting state (a loaded zero-turn window above a floor with no
  refusal) or a rows window whose taken-on floor cursor still owes its
  below-floor read holds or a refused zero-turn window above a floor stands,
  the refused older cursor while a refused older read stands (the same floor
  cursor on a zero-turn window), otherwise the newest page), a trim or
  cut re-fetch, the retry a refused conversation's seat return sends when the
  refused read retries the newest page (any refused conversation), its retry
  control's same newest-page retry when it draws no rows, and a settled-turn
  reread cue. **A refused subscribe is not
  answered by a page read.** A sessionless seat's refusal is non-terminal and
  stays live: when its session appears the server pushes its full record on
  the same subscription (`push: "session"`), with no newest-page `more` and no
  second `subscribe`. A drawn seat whose occupant is swapped receives
  `push: "replacement"` after the seal frame, with no newest-page `more`. A
  pushed record is adopted without asking the newest page; an empty tail
  window it lands still walks its floor cursor with a below-floor
  `more before=<floor cursor>`, and a floor-waiting window's read wait applies.
  Any terminal
  subscribe refusal - a record read that did not finish inside its
  240-second bound, or any other refusal that ends the subscription - is
  answered once by its `error` carrying the ask, releases the subscription
  and prunes any owed or in-flight push, so no pushed record follows it. A
  non-seat subject's refusal has no pushed record to expect: pushes exist
  only for a session subject. A refused page is drawn without a timed re-ask.
- **`seat_frames {slot, epoch, frames, ask}`** - in answer to `seat_range`: the
  frames numbered in `from..=to`, oldest first, each `{seq, update}` with the
  update in the same shape a live `update` carries - so a repaired frame folds
  through the same pipeline a live one does - and the `ask` id the range ask
  carried. **The range is answered from the
  seat's own window while it holds the frames, and from the session's
  transcript below that**: the transcript's own newest rows cross, at most
  256 frames and 4 MiB (the answer's byte budget, well under the client
  socket's 256 MiB inflate limit), numbered to end at `to` (the range's
  end), because what a frame was numbered is minted in memory and written
  down nowhere. The client resumes exactly where it was reading rather than
  asking again for a stretch that can never arrive.
- **`document_read {session, path, document_kind, bytes, reviewable,
content_hash, threads, reviews}`** - in answer to `document_read`: the
  seat it was read for, the resolved absolute path the viewer addresses by,
  the kind the read detected (`markdown`, `pdf`, `text`, `html`, `svg`, or
  `{"other": "<extension>"}` kept as itself), the bytes base64 - the ceiling keeps a
  document inside the client socket's 256 MiB inflate limit (at the 190 MiB
  ceiling the base64 text is about 253.3 MiB; the 10 MiB default is well
  inside) - whether the DOCUMENT is reviewable, which is its own fact:
  markdown, text, HTML, SVG and the hand-off's commentable code extensions
  (`rs`, `ts`, `mts`, `cts`, `tsx`, `js`, `mjs`, `cjs`, `jsx`, `svelte`, `py`,
  `go`, `json`, `toml`, `yaml`, `yml`, `sh`, `bash`, `zsh`, `css`, `xml`,
  `sql`, `kt`, `kts`, `markdown`, `ini`) are, while a PDF, an extensionless
  file, a binary and an unknown extension are not, so the viewer's door does
  not depend on how the page was reached - the document's own hash as DECIMAL DIGITS (the same convention an
  anchor's `content_hash` crosses under), and the document's scope read:
  its comment threads - each carrying a `resolution` naming where its
  anchor sits in THIS document now, re-found by its first captured line,
  or `outdated` when the revision left it nowhere; an HTML or SVG read's
  threads cross with `resolution: null` and the client viewer places them
  against its rendered DOM, and a read whose bytes are not text carries no
  landing at all, so `resolution` is `null` for every thread - and the
  reviews they were filed into. A thread anchored to an HTML or SVG element
  carries the additive `html` object on its anchor (absent on code, tree and
  Markdown document threads): the author key, quote, prefix, suffix,
  occurrence, label and display path. `session` is
  named back so a client holding two seats routes each answer to its own
  viewer; a refused read comes back as an `error` naming `document_read`,
  under the seat that asked - and so does one whose review store could not
  be read, because an answer with no comments would draw an uncommented
  document.
- **`file_content {session, path, sha, content}`** - in answer to
  `file_content`: the three names of the ask back - so a page holding two
  seats, two scopes or several files routes each answer to its own ask, and
  the scope it names is the one that asked rather than the one on screen -
  and the read under `content`: `{"state": "read", "lines": [...],
  "truncated": bool}` for a read, `{"state": "failed", "why": ...}` for one
  that could not run. There is no `error` arm.
- **`reply {reply_to, body}`** - in answer to a command that asked for one.
- **`browser_view {id, profile, tab, controller, viewers, viewer, editable}`**
  - one row's viewer state (a tab or a person window): the wire id the binary frames carry, the
  profile's key, the tab's number, the controller's viewer id when one holds
  the role on that tab, how many clients are attached, **this connection's
  own viewer id** - the number `controller` names when the bar is this
  client's to draw a release on - and whether the page's focused node is
  editable, which the phone's soft keyboard follows. Sent on attach and
  whenever one of them changes, so every viewer draws the same truth about
  who is driving. **A v32 server sends no `editable`**, and a client carries
  its absence as an answer it does not have rather than as `false`.
- **`browser_nav_state {id, tab, can_back, can_forward}`** - where the viewed
  tab's history sits: what the takeover bar's arrows may do. Sent on attach,
  in answer to a move, and whenever the PAGE navigates on its own - a link
  click, a redirect or a same-document move - so the arrows do not wait for
  the next open.
- **`browser_tabs {id, profile, up, connected, closing_at_ms, rows}`** - one
  profile's tabs, pushed to a connection that asked with `browser_tabs` once
  per change: the same list the ask answered above, in the frame's own shape.
  The strip draws its rows from this rather than polling.
- **`browser_surface_failed {id, tab, reason}`** - the viewed tab's browser
  stopped. **Said out loud**, because a frozen last frame reads as a slow
  page and the person has no way to tell the two apart.
- **`terminal_view {seat, id, cols, rows, seq, screen, viewers, viewer, controller}`**
  - one terminal's screen as a VT stream a client can draw, and where the
  byte stream continues from: `seq` is the last sequence the repaint
  reflects, so a chunk at or below it is one the screen already carries;
  `viewer` is this connection's own viewer number and `controller` the
  viewer holding the person's control, `null` when the agent does. Sent on
  attach and on a resume, never as a reply: the attach's `reply` is its own
  `{"ok": true, "id": ...}`.
- **`terminal_control {seat, id, controller}`** - who holds the terminal's
  input, pushed to every viewer on a take or a release: the controller's
  viewer id, or `null` for the agent. Every bar draws the same truth about
  whose keyboard it is.
- **`terminal_changed {key, terminal}`** - a seat's terminal opened, changed
  or closed, as an `update` frame and not a message of its own: the summary
  carries the id, the shell, the cwd, the size, whether the shell is alive,
  the state (with its `source`), the title and whether a hand-off holds it.
  `terminal` is `null` when the terminal is gone. **It is pushed when a
  marked shell's state changes** - a command starts, a command finishes, the
  shell exits - and on an open, a close and a hand-off park or resolve. **A
  markless shell publishes no running-to-idle transition**: its state is
  pushed only right after PTY output, when the quiet window cannot have
  elapsed, and at shell exit, so a markless command's finish stays unshown
  until a park or resolve announce, the shell's exit, or a whole-record
  read.
- **`browser_file_dialog {id, tab, multiple}`** - a page asked for a file.
  The client platform opens this machine's picker and answers
  `browser_file_answer` under the same id; `multiple` is whether the page
  accepts more than one file and `tab` is the tab that asked. **Only the
  controller of that tab is asked** - a watcher, or a viewer on another tab,
  is sent nothing and does not cancel it. With no controller the chooser waits
  for the agent's own `browser_file_upload`; CEF's own dialog is the fallback
  when no driver is attached.
- **`browser_download {tab, name, data, error, dropped, lost}`** - a page's
  download finished on the server. The client platform opens this machine's
  save door and writes `data` (base64), or says `error` and writes nothing; a
  file past 32 MiB is refused in words rather than handed over. `dropped` is
  true when the offer was lost before this viewer read it (the backlog's
  ceiling), so the platform titles the notice as a loss rather than a save
  that failed; it is false, and absent from an older server, for every
  download the host actually finished. **A lost offer is the profile's, not a
  tab's**: that notice carries no `tab`, and `lost` says how many were
  dropped, so the platform reads one loss or many from it. **Only a controller is sent one** -
  the controller of `tab` for a save, and of its own tab for a profile-level
  notice - and the server's own copy is removed once it has crossed, whether
  or not a viewer took it.
- **`error {what, why, seat, dispatch_id, ask, epoch}`** - `what` failed and `why`, in
  the core's own words. `seat` names the conversation a refusal belongs to
  where it belongs to one - a refused `subscribe`, `more` or `snapshot_push`
  fault names the seat it refused - and `dispatch_id` the dispatch the refused
  press made, so only that press hears its own refusal; both are `null` where
  they do not apply. `ask` rides a subscribe or `seat_range` error and echoes
  the ask id that failed, or a `client_message` decode-failure error echoing
  the raw frame's `ask`; it is absent when the frame named none and on every
  other error, a `snapshot_push` fault included. `epoch` rides only a
  `seat_range` error and echoes the epoch that ask named; the key is omitted
  when the ask named none and on every other error, never `null`.

## What a subject carries

The whole set, so a client author can see what is reachable without
reading the code. A subject's `snapshot` carries all of it, and its
`update`s carry the pieces that change.

**`home`** is the fleet: every project, every account, and the app-level
facts a row is drawn from.

| Field                                  | What it is                                                                                                                                                                                                                                                                                                                                                                                                   |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `projects`                             | One row per project: `project` (name, org, key, path, display_path, accounts, fallback_accounts, `has_model`, `last_activity` - the newest catalog session's last activity, or null), `work` (branch, changed, gate) read at the project's own path, `would_bind`, and `chip` - the account the row binds and its state. The board's own detail - rows, schedules and connector sets - is the `board` subject's (#2517). |
| `fleet`                                | One glance per project, for the home's own fleet row: how many seats are live against the project's cap, the queue (ready and unowned), the rows waiting on the user, the project's total row count, and the project's own misses by name.                                                                                                                                                                   |
| `fleet_refused`                        | Why the fleet's task-derived values could not be read, in the server's own words: the durable task table failed to load at boot, so the fleet's counts, waits and misses would read as none over a live board. **Absent, not null, when they were read**, which keeps a healthy snapshot the shape it always had. The rows still ride `fleet` with their seat facts and doors, and their task-derived misses are not derived at all in this state; only what comes from tasks is unknown.                                                                                                                                                          |
| `agents`                               | Every seat's row: slot, label, lifecycle, what it is waiting on (the ask's kind, how many wait behind it, and the ask's own sequence), when it was last active, why it failed if it did, `tree` (the seat's own directory, home-shortened, only when the thread runs somewhere other than its project's), and `work` (branch, changed, gate) read at that seat's OWN directory, which for a thread is its worktree and not its project.                                                                                                                             |
| `unseen`                               | The seats whose last turn finished while nobody was showing them. A mark is drawn from this, and nothing else can reconstruct it.                                                                                                                                                                                                                                                                            |
| `accounts`                             | Loading state per account, whether all of them settled, the gateway listener's ready state and port, and each account's cached usage snapshot.                                                                                                                                                                                                                                                              |
| `connectors`                           | The connector liveness: Gotify's connection, Slack's workspaces and whether the stored subscription set failed to load. **What a project is subscribed to is not here** - those sets are per project and ride the `board` subject's project row.                                                                                                                                                            |
| `dictate`                              | Whether dictation is on, the per-model fetch and load state, and where the models land.                                                                                                                                                                                                                                                                                                                      |
| `voice`                                | Whether `[tts] enabled` is set, and where the speaking model's files land.                                                                                                                                                                                                                                                                                                                                    |
| `forge_version`, `forge_version_short` | Which forge build is serving the socket. A client draws it as the `server` build beside its own `client` build.                                                                                                                                                                                                                                                                                              |
| `boot_id`                              | The server run's own identity, minted once per process. **An ask's sequence restarts with the run**, so a client scopes the asks it has announced by this - a mark from a dead run can never match a live one.                                                                                                                                                                                              |
| `service_status`                       | The statuspage's last answer, `null` for healthy or unreachable.                                                                                                                                                                                                                                                                                                                                             |
| `biometric`                            | The enrolment list: `outcome` and `value`, each device's id, name, creation time and each purpose with its creation stamp and its last-use stamp when it has one - never a wrapped blob. The read may be failed, with the reason in `value`; moved by `biometric_enrolments_changed`. |
| `vault`                                | The shared session's `locked` state and `idle_minutes` bound, or `null` when no `[vault]` is configured; moved by `vault_lock_changed`. |

**`board {org, name}`** is ONE project's board: the rows, schedules and
connector sets the board page and the session rail draw. It is a subject of its
own because a home read used to happen on every update that covered the fleet,
and these fields were most of a ~708 KB home read for a page that draws none of
them (#2517). **The subscription names its project** (`{"board": {"org": "..",
"name": ".."}}`), and a project the server holds no roster entry for is refused
(#3384). A fleet-wide read walked the held seats of every project whenever a
copy's content moved (the sample's cache missed on any change), up to ~63 s on
the live fleet, and every seat open queued behind it.

| Field      | What it is                                                                                                                                                                                                                                                               |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `projects` | Exactly one entry, the project the subscription named: `project` (its identity - `org` and `name`; the rest of a project's view is the home's), `rows` (at most 100 of the project's LIVE rows - a terminal row has left this read - ordered Waiting first, then InProgress, then the rest, each in the window's fields only: a task with its worked time, ages, owner liveness and marks, plus its rollup, its epic's subject and its `blocks` (the ids of the live rows waiting directly on it, sorted); a row's `detail` brief and its history are `tasks__get`'s, or a `task_detail` command's when a drawer opens), `rows_total` (the live row count before that 100-row bound), `crons`, and `connectors` (this project's own gotify and slack subscription sets). |

**`archived`** is the closed view, read once each time the board's
`archived` toggle opens: one entry per project with `project` and `rows`,
the terminal rows still in the live set followed by the archive, each a task
carrying its `archived_at` where it has one.

**`board` is patched when the variants that move it land**: `tasks_changed`,
`task_detail` (one row read whole, answering a `task_detail` command),
`cron_schedules_changed` and `connector_subscriptions_changed`, plus the
seat events its rows' `stale` mark is read from (`spawning`, `connected`,
`session_replaced`, `releasing`, `connection_failed`,
`thread_status_changed`). **Only the project the subscription named counts**:
each of those frames is delivered, and patches the board, only when the seat
it names or routes to belongs to that project. A row's ages and its time-derived marks move with
the clock and no frame announces that; **no beat re-sends the record for
them** - the page derives them at draw time from the row's own timestamps and
the instant the record landed (`client/src/board/clock.ts`, whose window is
pinned to the core's own constant by a test). The home is patched for
`tasks_changed` too, because its fleet row's counts are derived from the same
tasks; it is not patched for the other two, because its record does not carry
them.

**`session <org>/<project>/<label>`** is one seat: its record, its
conversation, and what the composer is doing.

| Field                         | What it is                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `slot`                        | The seat itself.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `header`                      | The occupant's session id - the one a copy control hands out, and `null` when there is no occupant to name (nothing started, nothing connected yet, or one dropped after a sign-in or a failed connection) - the resolved model and the catalogue a picker draws from, the non-default engine the seat's last launch resolved - `cli` when the seat runs the CLI - and `null` for the built-in engine or when the seat holds no launch record (the seat's own last launch, never the project's configured engine, written when a launch stamps it), the effort level, the permission mode, context usage, asked for on the reads that encode a subject when the seat has none, again when a turn finishes on a seat a page shows, and again when a compaction settles, a page or not (the socket issues the ask whether or not an agent is behind the seat, so where there is none it is refused and nothing reaches the CLI; the answer lands as a `context_usage_snapshot` update only where there is one) and whether a turn is in flight. `seq` is the number the seat's next numbered frame will carry (the `voice_audio` clip, the five take frames `dictate_started`, `dictate_level`, `dictate_transcribing`, `dictate_progress` and `dictate_ended`, and the connection-built forged delivery turn and `read_call_output` answer are unsequenced and do not advance it; `dictate_overrides` is a numbered seat frame and does), and the occupant's session id beside it is the epoch that number belongs to: a client that attaches mid-stream reads where the stream stands, so the numbered frames it hears from here continue the count it holds rather than looking like a gap.                                                   |
| `conversation`                | The NEWEST turns, in order, with the compaction count and the cursor above them (`cursor`, the same handle a `more` answers with) - up to twenty of them, the same page a `more` answers with, so a client seeds its conversation from this answer and asks for what is above it rather than for the page again. A fired prompt's frame in a turn's `messages` carries its own `cron` block, the schedule the dispatch recorded. **A record whose `conversation` carries no `cursor` is malformed**: the client reports it to the console and does not take the page, keeping the conversation it holds; a swap to another occupant with such a record leaves the held conversation in place. (Fewer than twenty when the held window's 64 MiB byte ceiling has dropped messages off its front, or when `[server] first_frame_cap_kb` holds the page below that many turns: the newest are kept, a turn over the budget is served in pieces of its own, and the front of what it keeps is where the walk below the floor begins.) Each turn carries `key` and `messages`, the frames the turn ran as. The live `update` stream carries those too, and every served path folds thinking-token appends into ONE frame per dispatch carrying the summed `estimated_tokens_delta` - the stream by its flush, a page or a `settled_turns` delta by the frames it serves (a piece of an over-budget turn folds its own counters and no others) - except the whole leading run of counters when the piece opens on one (the window's front cut can land inside a running turn, and a budget cut can too; a client pairs such a page or delta piece with the copy it holds by the run's own stamps, so the run is served as itself). A page's or a `settled_turns` delta's frame adds `folded_from` and `folded_frames`: the range's first stamp and how many frames the one stands for, so a client landing it knows which counters the frame already covers. **A page, and a `settled_turns` delta built as one, also serves only the latest copy of each frame a turn repeats** - a call's `tool_progress` heartbeats, a hook run's progress, a sub-agent task's progress - and one handshake, status line, background-task list, command list and VCS state per page or delta. Each of those draws no row of its own on either path, and its latest copy says everything the earlier ones did, so the page's or delta's fold pays for them once: the Playground orchestrator seat's open turn measured 1,669 counter frames and 65 progress ticks among 1,934 frames of one turn. **A workflow's `task_progress` tick is exempt and served every time**, because the chat fold draws each tick's phase tree as its own row and the read and the live path must show the same rows; every lifecycle frame (`task_started`, `task_updated`, `task_notification`, the hook pair) is served every time for the same reason. The `tool_progress` heartbeat is the one stated asymmetry: its live row is the fold's provisional fallback rather than a face, and a beat is an elapsed-time snapshot, so a page or delta shows the last beat where a live reader sees each - the live stream still crosses every one. The two differ elsewhere: a forged frame carries the id its prompt or delivery was minted under, which is the id the read's copy of the same row carries - the two pair on it - while a frame the CLI sent carries the CLI's own. A page or a `settled_turns` delta differs the other way as well - it carries an ending for a backgrounded task's call as a frame of its own, which the stream never sends - so read these as the ones this row states rather than as the whole list. **Every path to a client carries the same bound on a frame's structured record**: a `tool_use_result` over `[server] tool_record_cap_kb` is reduced to the keys a client draws (a mutation's patch and outside-edit mark, a question's answers and notes, and a Bash call's edit diff), and arrives as a `{omitted, bytes}` marker only when that reduction is still over the cap. The transcript keeps the record whole. |
| `work`                        | The working tree as state: branch, how much changed, and whether git runs here.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `git`                         | The tree behind the row's depth: `default_branch` (which branch the tree is measured against), `worktree` (the uncommitted files, each with its path, added and removed counts and its `status` - `modified` / `added` / `deleted` / `renamed` / `copied` / `typechange` / `unmerged` / `untracked`) and `ahead` (the branch's `commit_count`, the chain itself - each commit a short `sha`, `subject`, its own `stats` and the instant it was committed in unix seconds - and the range's own `stats`) all come from one scan, and `base` is what the work store holds for the base `ahead` is read against - `local`, `current` or `unverified` from this server, `behind` as a value a client still draws, `null` only before any read has written one. A scan only kicks a refresh for a remote-tracking default and never waits for it, so the stored state is the last completed refresh's measurement - a watch pass's kick, or a review page's own read (the one that waits when the seat has no session) - or the state a review-scoped read wrote: `unverified` when it found no stored measurement inside the store's window, or `local` from its probe of a base with no remote-tracking ref. An ordinary read can therefore cross `unverified` or `local` with no check ever completed; `base` may be older than the scan beside it, because it is carried across scans that do not refresh. Beside it sits `base_error` - what the work store carries beside the state: git's own first line for a refresh that could not run, `null` when it ran or no measurement has landed - carried with the state so a page that hears the row names the reason rather than only that the base could not be checked. Every `stats` block carries the full totals and the busiest files up to the scan's cap of seven, each classified with the same statuses the uncommitted layer speaks; the chain is capped at the scan's walk. `null` layers are nothing to state - a clean tree, an unscanned one - and it moves with `work_changed` frames like the row above it. **`base` is what makes a base-only move news**: an upstream advance the branch does not contain moves `origin/main` while the branch's own count and chain stay exactly as they were, so that field is the one that changes. **A completed check is itself news**: a refresh that landed after the row was taken is pushed on the seat's next watch pass whenever its state or its `base_error` differs from what the row already states, because a page that drew the base unchecked is waiting for that check; a check that found exactly the same thing again is not news. |
| `pr`, `closes`                | The open pull request this seat's branch is on - its number and URL, and whether it is a `draft` - and the issues it closes, which is the `PR #N -> closes #M` line a view draws under its PR row. `null` and an empty list when there is none, or when the branch is not pushed. **The record carries the PR the seat's last scan knows**: the lookup is one network call, two when it finds a PR (the second fetches its closing issues), and a record read never waits on it - a cache past its refetch window is served as it stands and the seat's own watch looks it up on its next pass, pushing the corrected row as `work_changed`. So a first open after that window can draw the previous value, or nothing when the seat has no scan yet, for about two seconds when the lookup finds a PR and about one when it finds none. A seat with no session has no store to serve and no watch to correct it, so its record still looks the PR up on the read.                                                                                                                                                                                                                                                                                                   |
| `diff`                        | The changed files with their raw hunks - data, never a rendering. `null` on every read that is not the review page's own (`review: true`): an ordinary record read, an ordinary seat page's reconnect or a patch re-read carries no hunks. Both layers the `work` row's state describes (`worktree` against `HEAD`, `branch_ahead` against the merge base), each `clean`, `populated` or `scan_failed`; a populated file carries its path, the old path a rename came from, its status, `binary` / `submodule` / `truncated` flags, and the carried lines with their kind, text and line numbers. Bounded per file and per read - 400 lines and 32 KiB per file, 512 KiB of carried line text over 100 files - with every cap that bites flagged. Beside the two layers sits `base` - `local`, `current` or `unverified` from this server, `behind` as a value a client must still draw - the state the read answers for the base the diff is measured against. A successful refresh trusts the ref its explicit refspec wrote and answers `current`; a fetch that could not run reads no remote tip, so it answers `unverified` with git's own words and no lag count. `behind` is `{"behind": {"behind": N}}` in JSON (serde nests a struct variant under its name); this server no longer measures one. An ordinary record read never refreshes the base and carries no `diff`; the base state that crosses on it is the `git` row's `base`, what the work store holds - the last completed check's measurement, or the `unverified`/`local` state a review-scoped read decided and wrote into the store; `null` only before any read has written one. A review-scoped read (a subscribe with `review: true`) answers at once on a seat with a session: the last completed measurement inside the store's window, words and all, or `unverified` when it holds none, and kicks a throttled background refresh whose measurement answers the next read. **A check outside that window is held and ignored**, so a base drawn as `current` can be up to four minutes old, and the record carries its state rather than its age. **A seat with no session has no watch to deliver that measurement**, so its review read runs the refresh and waits for it; and a local base runs no fetch at all, the read probing whether it can lag behind anything and answering `local` when it cannot. The measurement then reaches the page as a `work_changed` frame, and the page's own read against it answers the checked base. `null` when there is no branch layer. Beside it sits `base_error` - git's own first line for a base fetch that could not run, `null` when the fetch ran or no branch layer is drawn; a measurement a completed refresh left carries its failure words beside its state, so a reused answer names them too - so a page names what failed rather than only that the base could not be checked. Read on the review page's own read and never a patch field: a stored scan past its window is taken again before the review read uses it, so its hunks are at most that window older than the row beside them; a branch layer or working tree moving re-reads the seat for the review rows' placements and excerpts, never to patch hunks, and a diff with no branch layer carries neither `base` nor `base_error`.                                                                                                                                                                        |
| `file_index`                  | Every file under the session's scan cwd, walked with the user's own gitignore preference and with the root's own `.git` dropped whether or not that preference is on, and pushed as `file_index_changed` when a walk finds it moved. The walk follows the seat's change watch: writes inside one poke become one walk, a still tree is walked at most once per five seconds, and a frame goes out only when a walk finds the index differing from what the seat's readers already hold - the record's snapshot, or the frame last announced.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `mcp`                         | The session's MCP servers, their status and tools, and the failure when the read did not complete.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `processes`                   | The last walk of the session's process tree, or `null` for a seat nothing has walked - a seat a client holds is walked once a second and its movement is pushed as a `processes_changed` update, a seat nobody holds is not walked at all, and a session ending clears it.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `background_tasks`            | The seat's live tasks: the CLI's background registry plus the long foreground calls it announces on `task_started` and ends with a `task_notification`, a terminal `task_updated`, or the turn the call ran in, each entry saying whether the CLI backgrounded it (`is_backgrounded`), with the line the row leads with, the command its own call carried and the call that began it. The processes feed leads its rows with these, because a backgrounded bash is detached from claude's tree and the OS walk cannot see it for itself.                                                                                                                                                                                                                                                                                                                                                                                      |
| `monitors`                    | The watches the session has running.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `terminal`                    | The seat's terminal as the strip draws it, `null` until one is opened: the id, shell, cwd, size, whether the shell is alive, the state (with its `source`), the title and whether a hand-off holds it. Pushed as `terminal_changed` when a marked shell's state changes and on an open, a close and a hand-off park or resolve. **A markless shell publishes no running-to-idle transition**: its state is pushed only right after PTY output, when the quiet window cannot have elapsed, and at shell exit, so a markless command's finish stays unshown until a park or resolve announce, the shell's exit, or a whole-record read.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `pending_asks`                | Every prompt the seat is holding, oldest first within each kind that keeps arrival order, the held kinds leading (a Slack draft, a browser hand-off, a document hand-off, a terminal hand-off, a held vault call or batch, a held configuration write); the vault registry keeps no arrival order, so its own cards have none to offer. Two questions of one batch or two calls that ran in parallel park several at once, so this is what a client that attached mid-batch reads.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `pending_ask`                 | The front of `pending_asks` - the prompt a client that draws a single ask waits on, `null` when there is none. Kept beside the list so a client reading only this one still draws the oldest ask.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `reviews`                     | The review threads and the submitted reviews, each read separately so an unreadable one is not reported as empty. Each thread row carries its `resolution` - where the anchor lands in the branch content this read scanned: placed at a line (with the line it moved from, when it moved; a commit-scoped landing names no `moved_from`, its recorded number counting in the commit's numbering), or outdated with the reason the anchor could not be placed (the anchored code is gone, or matches more than one place), and `null` when the read has no landing to report - and, for a non-commit thread it placed in a branch hunk, `excerpt`: up to five lines from the branch hunks around the placed line on the anchor's side, the window the chat's review excerpt draws. `excerpt` is absent when the read placed nothing in a hunk, for a commit-scoped thread (one written inside a commit, whose line counts in that commit's numbering - see the review page), for a thread numbered against another base, and for `tree_reviews`, the seat-tree half beside this one: the files page's threads, each placed against the seat's own working files by line content and neighbours in the same `resolution` shape, with no `excerpt` on any row and `null` when no landing could be taken. A read scans the branch content for these whenever it is the review page's own, or an ordinary read meets any thread anchored against the default branch over a populated branch layer, even when the record's `diff` is `null`. An ordinary read over a branch layer that is `clean` or `scan_failed` leaves its threads unplaced and excerptless without a scan; the review page's own read still scans for its worktree layer, with its threads unplaced and excerptless when the branch layer is not populated.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `slash_commands`, `subagents` | What the CLI last advertised: its commands and its agent-type catalogue, pushed as `slash_commands_changed` / `subagents_changed` when a turn's init (or a plugin reload, for the commands) moves them.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `state`                       | The seat's scan cwd, `queue` - the prompts still waiting in the CLI's queue, oldest first, each `{uuid, source, text}` - and `voice_listeners`, the clients with voice on for the seat - this one too while its switch is on. The queue is a fact about the seat, so it is read here as well as followed on the stream: `prompt_queued` adds a row and `prompt_lifecycle` settles it. `voice_listeners` is what a late attach seeds its control from before any `voice_mode_state` arrives.                                                                                                                                                                                                                                                                                                                                                                 |
| `composer`                    | What the composer is doing: the machine turn running on the seat (`machine`, `handoff` or `compacting`, `null` when it takes input), the push-to-talk key and mode `forge.toml` configures, and the last landed take nobody has sent (`notice`, with `carried: true` and the `surface` whose capture began it - `null` for a server-side take or a client older than the field - which a page reads back after a reload). **No take**: a take belongs to the connection that started it, so its meter and its phases ride that connection's own updates and never the record. The asks it is answering ride `pending_asks` rather than being copied here.                                                                                                                                                                                                         |

**`usage`** is the token/cost pool, scanned on the ask.

| Field                                | What it is                                                                                                                                                                       |
| ------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `today`, `week`, `month`, `lifetime` | One window each, holding the same two groupings: `by_model` and `by_project` rows of tokens and notional cost, plus the `total` row. Each list is sorted by cost, descending.    |
| `pricing_available`                  | Whether a price table was loaded when the report was built. `false` means every cost is a placeholder zero, which is why it crosses rather than being left to a client to infer. |

**Nothing updates this subject.** It is a scan of the session-JSONL pool,
not a feed: no update announces that a transcript's tokens moved, so a
subscription is answered once and then hears nothing. A client that wants
the current numbers asks again by subscribing again.

**`dictate_models`** is the models page's read: the models forge runs, what
each role is, and where its choice came from. It is a subject of its own
rather than a field of `home` because the models page draws the whole read
and home carries only the enabled flag, the preflight snapshot and the model
directory, without the in-use rows, joins or speaking status.

| Field        | What it is                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `enabled`    | Whether `[dictate] enabled` is set. Carried rather than inferred from an empty `in_use`, which `[dictate] enabled` unset with `[tts]` off empties, while a switched-off section still carries the speaking row when `[tts]` is on.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `models_dir` | Where the dictation models land, or `null` when the platform has no usable cache directory and none was configured.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `speaking`   | The speaking role's own status: `enabled` (whether `[tts]` is on), `models_dir`, `voices` (the installed voice ids) and `voice` (the reply voice id - the configured one, else the engine default).                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `in_use`     | One row per model the role runs: `role`, `file`, `size`, `sha256` (what the resolved spec declares: the pin's digest, the cleanup feed's published sha256, the speaking record's digest, or the active speaking variant's compiled digest when no install record exists, or `null` for a dictation role resolved from its installed record (which keeps none) or for a feed-resolved file with no published digest - the transcribe feed publishes none), the preflight `state` for a dictation row (`pending`, `downloading`, `verifying`, `fetched`, `loading`, `ready`, `failed`) or the speaking row's own state (`pending`, `downloading`, `ready`, `failed`) from its install, `facts` - what the resolved spec declares about the checkpoint (quant, parameters, licence, runtime) - `catalogue`, the catalogue's entry for this file from either listing joined by file name alone, carrying that entry's own byte length beside the spec's, and `from`, where the choice came from (a `[dictate]` or `[tts]` config key, or the compiled pin). The speaking row follows `[tts] speaking_model` or the compiled pin, and its `catalogue` is `null` because neither listing carries the Hub file's name. |

**The boot's catalogue landing and the preflight's load signal.** The core
fetches the feed at boot when `[dictate]` is enabled and its cache is stale,
and the `dictate_models_changed` update carries the whole snapshot when it
answers (and when the boot's model resolution lands, or the speaking install
moves),
while the subject's patch carries only the fields that moved, so a page that
attached mid-fetch hears the result without asking. `dictate_availability`
reaches this subject too: when the preflight finishes loading the dictation
models - which it announces with that update alone, on success only - the
subject is marked dirty and its patch carries only the fields that moved, so
a page that read while the preflight was still fetching draws the loaded
chips without asking. A dictation model's per-state move sends nothing.

**Two representations of one conversation cross, and they agree.** A
settled turn arrives by `settled_turns` as the rows added since the previous
turn end, built as a page's turns are: the same fold, counter folding naming
the range with `folded_from` and `folded_frames`, the same pruning of
repeated transient frames, the same tool-record caps, and the same
byte-budget pieces. A rendered turn with several Results settles across
several turn-end deltas, each carrying only its own new rows under the same
turn key, and the client merges them into the turn it holds. **A delta over
the byte budget carries only its newest piece(s) under the budget, with no
cursor**: older rows remain only if the client already holds them (from live
frames or a page carrying a cursor), until a reader page. The turn in flight
arrives as the same CLI frames, one `update` at a time - except that a run
of consecutive token appends inside one flush crosses as ONE frame carrying
what they grew by summed, and a page folds a whole turn's appends into one
frame per dispatch the same way, naming the range with `folded_from` and
`folded_frames`. The two sides differ in how many frames carry a turn's
growth, never in the growth they add up to. **A client folds both with one
rule of its own** - how a run of tool calls groups, the labels it draws and
the tail it shows - and the two meet with nothing to reconcile about their
shape, because the frames are the same shape on either side. The one thing
the server keeps is the turn boundary where a page or a `settled_turns`
delta has one. **A page or a `settled_turns` delta cut inside an over-budget
turn can part a call from its result**, because its pieces meet at a frame
boundary rather than at a fold's: a page's pieces can land as separate rows,
while a `settled_turns` delta's pieces rejoin the held turn (the client
merges pieces of one exchange by shared frames), and the seam remains that
cut. Where a turn BEGINS is a fact about the session, and how its work is
drawn is not. Neither view is
short of a token for the fold: both draw a turn's estimate as the sum of the
deltas, so the two agree on the number where they differ in frames. **What
can differ is the id, and only for the forged frame below.**

**Not every frame on the stream is the CLI's, and for the forged kind the
id is the tell.** A prompt handed to `claude` on stdin is not echoed back,
so forge forges the user turn itself and sends it as a `chat_appended` like
any other frame. **A prompt that rides the CLI's queue is forged at its
`started`** - a person's send, a delivery (a cron fire, a Gotify
notification, a Slack message, a peer comm) and a review nudge - because
that is where the CLI took it, and a row forged at dispatch sat above the
answer a running turn was still writing. **Forge's own machinery is forged
at dispatch** - a thread kick, an auto-continue, a board chase, a board
notice - and so is the delivery-failure notice, whose words are not a turn
the conversation opened and whose row is their only carrier. **The folded
frame is the other kind, and its id is the CLI's**: it is the last
arrival's, because the one frame stands for the run the flush carried.

**A prompt frame carries no `origin` since v27.** The field said whether
the core's own input handler or a view submitted the words, and it is gone
with the dispatch-time row it described: the row is drawn when the CLI
starts the prompt, so no frame needs it. A client older than v27 reads the
field as absent; what it draws for a dispatch is that client's own rule,
unchanged by the missing field.

**And it carries a `source`**, the same label the queued row wears: `you`
for a person's send, and the delivery's or the machinery's own kind
otherwise. A frame's shape cannot say this - forge's machinery forges prose
as the reader's own row on the frame a person's send uses - so it is the
one field that tells a reader's words from forge's when a client decides
whether new words should bring a scrolled-up reader back to the foot.

**A forged turn carries the prompt's own `uuid`**, the id the prompt was
dispatched under. The CLI stamps the prompt's id into the transcript it
persists - on the user row of a prompt that started a turn, and inside the
`queued_command` block's `source_uuid` when a mid-turn prompt is delivered
as an attachment - so the frame and the page's later copy of the same
message agree on it, and a client reconciles the two by id. It is also what
pairs the row with the queued prompt it answers: the `command_lifecycle`
frames carry the same id, so a page's own early copy of the row is held
until `started` lands and drained then.

**The server's fold and the client's are two readings of one conversation.**
The server folds a conversation into where its turns sit and the task
endings it holds, which is what its pages are cut on and what a carried
ending rides; the client's chat makes its own calls over the same
frames - its own unit fold, its own lifecycle carving, its own status
aggregation. The drawing is the client's, and the client's answer is the
one on screen.

**`dictate`** is one connection's dictation, and it is the one subject that
belongs to the connection rather than to a seat: a client takes it when the
socket opens and re-takes it after a reconnect, and every take that
connection starts rides it. It has no read state - the snapshot answer
carries `null` - and it hears the take family and nothing else:
`dictate_started`, `dictate_level`, `dictate_transcribing`,
`dictate_progress` and `dictate_ended`. `dictate_overrides` is not a take
frame and stays on the seat's subject; `dictate_availability` and
`dictate_models_changed` ride `dictate_models`.

The take family used to ride the seat's subscription and no longer does (protocol
34): a take's frames are written ahead of the seat's bulk, so a heavy seat's
snapshot or a run of seat frames cannot hold a take's meter or its end behind
them. **A take never overtakes a seal**: a `Spawning`, `Connected` or
`SessionReplaced` keeps its order with the frames it followed, and a take
that starts behind one waits for that write rather than jumping it. `key` on each frame is still
the seat the take records for - its landed words are that seat's conversation
- and `initiator` still gates it, so a second client subscribed to `dictate`
never hears another connection's take. The seat's own sequence numbers are
not involved: a take frame applies on arrival rather than in a seat's stream.

## What is not here

- **Anything drawn from the diff.** The changed files and their raw hunks
  cross, bounded and flagged (the session table's `diff` row); what does
  not is any rendering of them - glyphs, colours, folding, a tree,
  highlighting. The two heavier reads a review surface wants are here now:
  one commit's own diff (`commit_diff`, asked for on demand rather than
  carried on the record) and one file's whole content at a revision
  (`file_content`, above, for a between-hunk expansion). What is still not
  here is a diff against an arbitrary base.
- **The emoji set.** Which shortcodes exist is the typeahead's own
  business, so a client carries its own set rather than being handed one.
- **forge's own command table.** The commands forge handles itself, and
  what each one does, ship in the client bundle
  (`client/src/composer/forge-commands.ts`): the table is not a wire
  subject and the server serves no read for it, so a client carries its
  own. The names the CLI advertises on top of that are the CLI's own, from
  `slash_commands`.
- **The CLI's own surfaces.** `slash_commands` carries the names the CLI
  advertises, `/config` among them. Some of those names open a dialog the
  CLI itself draws; the name crosses and the surface does not, so a
  client that offers one is offering a command whose UI it cannot show.
- **Any rendering.** Glyphs, colours, weights, spacing, the order of a
  list and the label a row is spelled with are the client's. The test is
  whether removing a thing changes what the data IS or only how it is
  DRAWN.
- **A shipped client.** The client under `client/` speaks this
  socket, and it is what this page is for. It is a client rather than an
  instrument, and it runs from `just client-dev` rather than from an
  installed bundle, so what is missing is a released one rather than a
  consumer. The instruments are three, and they are not equal:
  `forge-protocol-client` and `forge-fold-cost`, both under
  `crates/forge-server/src/bin/` and neither installed nor shipped - the
  first by a normal build, the second only with `--features testing`,
  because it serves a fixture fleet - and the integration tests that open
  real clients against a server they start themselves.
  `forge-fold-cost` also measures: it prices one request in `ps` CPU time
  against an idle arm, on a server over a real transcript, and every arm
  prints the bytes and turns it moved so a reader can tell an arm that
  stopped seeing the conversation from one that worked.

## Today

The `forge` binary is the server: it boots the core and binds the
socket, so a running forge serves one. The client under `client/` is
what reads it.
