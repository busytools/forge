# forge.toml reference

`forge.toml` is the only file forge reads for configuration. It is
hand-authored; one family writes it - the settings
[host tools](./architecture.md#the-host-native-tool-families) (forge's own
tools, declared to the engine and answered by the host; `settings__index`
and `settings__get` read it, `settings__set` and `settings__unset` write
it) - and every write goes through the same
catalogue, validation and validated-temp-file writer, with the edit held
for the reader's approval before it applies. Nothing else in forge does. A change is picked up while
forge runs: the server watches this one file, re-reads it whole, and
applies what can take effect without a restart. A running session keeps
the account it spawned on and its model, except when the gateway's
rotation moves the account off an exhausted one or a `/new`, `/resume` or
handoff respawn re-evaluates the account and re-reads the project's
current `model`; its mode, cwd and child environment stay what they
spawned with. Its credential is resolved per request, so a re-minted
token reaches it.
Everything a subsystem reads per use takes the new value, and the table
below says what waits for a restart.

Two directories in the config directory have a relationship with forge:
the skills directory it used to install into, and the agent definitions it
ships. The 105 shipped skills no longer land at
`<config_dir>/skills/<name>/SKILL.md`: the built-in `claude-headless`
engine serves the catalogue as built-ins, and forge installs no skill
directories at boot. A session on `engine = "cli"` runs the reference
`claude` CLI instead and gets no shipped `forge-*` skills on disk: forge
writes none, and the sweep removes earlier copies. The sweep runs at every
boot, so the first boot after upgrading clears the old copies and later
boots keep sweeping. Forge removes any directory at `<config_dir>/skills/<name>/`
for a name in the shipped and retired catalogues (the 105 shipped names
such as `forge-handoff`, `forge-wizard` and `forge-review-loop`, plus the
19 retired names) whole, including any files put inside it; a symlinked or
non-directory entry at a catalogue name is left alone, and entries at any
other name are never touched. If `<config_dir>/skills` itself is a symlink
or not a directory, nothing is swept and one warning names it. The 34 agent
definitions land as `<config_dir>/agents/forge-*.md`. Forge installs them
at boot, compares every file byte for byte, and rewrites only what differs,
so an unchanged copy is left untouched. Only a temporary file the installer
itself left behind or a name the agent catalogue retires is ever removed;
anything else you put in the agents directory is left alone. That directory
is forge's own; `forge.toml` stays yours.

## Where it lives

```
<config_dir>/forge/forge.toml
```

`<config_dir>` is `$CLAUDE_CONFIG_DIR` when that variable is set to a
non-empty value, and `$HOME/.claude` otherwise. If `$CLAUDE_CONFIG_DIR`
is unset and the home directory cannot be resolved, forge refuses to
launch rather than substituting a path derived from the directory it
was launched from.

If the file is absent, forge exits with:

```
forge.toml not found at <path>; create it with at least one [[orgs]]
entry containing one [[orgs.projects]] entry
```

## The shape

Two things are required: at least one org, and at least one account.
Orgs hold projects. Accounts are the provider endpoints and
credentials forge can spawn a session under. An org names the subset
of accounts its projects are allowed to use.

Everything else is optional.

## `[[orgs]]`

An array of tables. At least one is required, or the load fails with
`no [[orgs]] entries in forge.toml`.

| Key                 | Type             | Required | Notes                                                               |
| ------------------- | ---------------- | -------- | ------------------------------------------------------------------- |
| `name`              | string           | yes      | Must be unique across orgs.                                         |
| `accounts`          | array of strings | yes      | Each entry must match an `[[accounts]]` `display_name`.             |
| `fallback_accounts` | array of strings | no       | Accounts the walk reaches after the pinned ones. Absent means none. |
| `browser_profile`   | string           | no       | The browser profile the org's projects drive unless they override it. Absent is `default`. |
| `engine`            | string           | no       | The engine every project in the org launches on unless a project overrides it, a thread's own record names one, or the spawn states one: `"forge"` (the certified `claude-headless` port, the built-in) or `"cli"` (the `claude` CLI). See [The engine](#the-engine). Absent is `forge`. |
| `slack`             | table            | no       | Written as `[orgs.slack]` with `workspace = "<label>"`: the `[[slack]]` every project in the org acts in. A project's own binding overrides it. Absent means no project in the org has one unless it binds its own. |
| `projects`          | array of tables  | yes      | Written as `[[orgs.projects]]`. An org with none fails the load.    |

`browser_profile` names the browser every project in the org drives. The
key is the org and the name joined - `browser_profile = "work"` under
`name = "Busytools"` is the profile `Busytools/work` - and its cache and
logins live under the server's `browser/profiles/Busytools/work/cef`. A
name is 1 to 64 characters of letters, digits, dot, dash or underscore,
and a bad one fails the load naming the key and the value. A project's
own `browser_profile` keeps the same name inside its org and overrides
the org's.

`accounts` is the account subset every project in this org may spawn
under. Rules enforced at load:

- An empty list (`accounts = []`) fails with `has an empty
accounts = [] list`.
- A name that matches no `[[accounts]]` entry fails, and the error
  lists the valid names.

`fallback_accounts` is walked after the org's `accounts`: a fallback
declaring the project's model outranks a saturated or bailed primary only
when the fallback itself is ready or saturated - selection ranks ready
accounts before saturated (the account's usage reading marks it
rate-limited) before bailed (a bailed account's probe failed - any error
at boot, or an authentication rejection or expired credential on a later
poll; the last resort), keeping the first in walk order
within a tier, so a loading fallback is skipped and a bailed fallback does
not outrank a bailed primary - and the primary is taken again once it
heals. The names also carry as
the fallback pin on the `accounts` subject. The list is validated at load
exactly like `accounts`: a name matching no `[[accounts]]` entry fails
the boot, naming the account and the valid names. An account may appear
in both lists; it is then a primary only.

`accounts` and `fallback_accounts` must also agree on any env that
changes the _shape_ of a request, not only where it is sent. A child's
env is frozen when its session spawns and the gateway never respawns
it, so after a rotation the next account is handed a request shaped for
the account the session started on. The live example is
`CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS`: OpenRouter sets it and Zai
leaves it unset, both declare `glm-5.3-flash`, and OpenRouter rejects
the beta shape the flag suppresses. A project declaring `glm-5.3-flash`
in an org holding both would spawn on Zai and then fail every rotation
onto OpenRouter; the way out is to change one of the two declarations
and start that session again.

## `[[orgs.projects]]`

| Key          | Type   | Required | Default | Notes                                                                                            |
| ------------ | ------ | -------- | ------- | ------------------------------------------------------------------------------------------------ |
| `name`       | string | yes      |         | Must be unique across _all_ orgs, not just within one.                                           |
| `path`       | string | yes      |         | A leading `~/` is expanded to the home directory. The un-expanded string is kept for display.    |

Project names are the argument `forge <PROJECT>` takes, and the key
per-project settings hang off.

## The engine

```toml
[[orgs]]
name = "Busytools"
accounts = ["Subspace"]
engine = "cli"

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"
engine = "forge"
```

`engine` names the binary a session's subprocess runs on, at either the org
or the project level. Two values:

- `"forge"` - the certified `claude-headless` port, resolved by name on
  `PATH`. This is the built-in engine, and what an absent key means. The
  port is *certified* when its behaviour matches the reference `claude` CLI
  under the port's own differential verification; the
  [install page](./install.md) names the current certified build and says
  where the artifact comes from.
- `"cli"` - the `claude` CLI on `PATH`.

A session on the `cli` engine has none of forge's host-native tool
families: the `claude` CLI does not speak the host-tools seam, so such a
session's tools are the CLI's own built-ins plus any external MCP servers
configured for it. That engine path is transitional: it is supported today
and goes once the `claude-headless` port ships as part of forge (no separate
engine binary to install), leaving every session on the built-in engine.

`engine = "forge"` (the default) requires a `claude-headless` build that
speaks forge's `hostTools` and `host_tool_call` seam. An older engine
binary ignores the `hostTools` field in the initialize control request and
the session runs without forge's host tools; forge logs a warning and
posts a session notice naming the missing surface, and the engine binary
must be updated to a build that speaks the seam. Update `claude-headless`
before upgrading forge. Roll `claude-headless` and forge back together: a
reverted forge against the newer engine has no working tool surface, so
restore the previous engine binary or set `engine = "cli"` and expect no
forge host tools.

The key resolves at spawn: a thread's own `engine` argument (see the
`agents__spawn` tool; an orchestrator states it to run the `claude` CLI on one
thread), or the engine recorded on the thread's row when a resume or boot
re-spawn adopts it, beats the project's own `engine`, which beats its org's,
which beats the built-in `forge`. Both levels accept both values, so a
project sets `"cli"` under an org left at the port to run the `claude` CLI.
An unknown value at either level fails the load, naming the org or project,
the value and the accepted values (`cli`, `forge`); an unknown value in the
spawn argument is refused by name at the call. `default` is not a value: it
was the CLI's old spelling, and a config that still says it fails the load
rather than being read as either engine - write `cli`.

The setting is portable across a synced `forge.toml`; the binary it names is
a per-machine artifact, installed on `PATH` like the `claude` CLI (see
[Install and build](./install.md)). Wherever the resolved engine is
`forge` - an explicit key, a thread's record, a spawn argument, or the
built-in default - and the machine's `PATH` has no `claude-headless`, that
spawn **fails rather than falling back to `claude`**, and the failure names
the binary and what chose it: an org or project key with its setting path,
the built-in engine, or the `agents__spawn` argument that set a stored
thread row's engine.

```
engine 'forge' needs the 'claude-headless' binary on PATH, and this machine has none; it was chosen by project 'forge' of org 'Busytools' (orgs.Busytools.projects.forge.engine). Install the certified port or set that key back to 'cli'.
```

The engine applies to the next session: a running session keeps the binary
it started on, and its next `/new`, `/resume` or handoff starts on the
engine the config names then. A thread spawned with an `engine` argument is
the exception: its choice is recorded on the thread's row, so its restart,
heal, `/new`, `/resume` and a `resume_session` while that row still exists
come back on that engine even if the project's key changes meanwhile. A
despawn deletes the row, so spawning the label again after one states the
engine anew or takes the project's key. Rollback to the CLI is setting the
key to `cli`, or despawning the thread and spawning it again with
`engine = "cli"` - a live label cannot be spawned twice. A binary older
than this vocabulary does not know `cli`: a config that still sets it at
any level fails that binary's load. Before it runs, put each `engine` key
back to `forge` - the project or org then launches the port, so that
machine needs `claude-headless` - or remove the key, which leaves the
enclosing level's key when that level names an engine, and otherwise that
binary's own default, the `claude` CLI.
Any stored thread row recording `cli` - from a spawn argument under this
vocabulary, or rewritten at boot from the old `default` spelling - is
equally unreadable to it: the older binary skips that row with a warning
and does not re-spawn the thread until a binary that reads `cli` runs
again. The transcript is untouched, so re-upgrading brings the thread
back; despawn a thread whose label must run under the older binary now,
and a downgrade that can wait needs no despawn.

## `[[accounts]]`

An array of tables. At least one is required, or the load fails with
`no [[accounts]] entries in forge.toml`.

| Key             | Type            | Required | Default | Notes                                                                                                                                                                                                                                                                                                                                                                                                                    |
| --------------- | --------------- | -------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `display_name`  | string          | yes      |         | Must be unique. This is the name orgs reference.                                                                                                                                                                                                                                                                                                                                                                         |
| `provider`      | string          | yes      |         | One of `"anthropic"`, `"codex"`, `"openrouter"`, `"zai"`. Decides how the account is probed and how its usage reads.                                                                                                                                                                                                                                                                                                     |
| `token`         | string          | yes      |         | The account credential. The flat token is mapped at load into the account's resolved env map under the provider's own variable (`CLAUDE_CODE_OAUTH_TOKEN` for `"anthropic"` accounts, whether or not they set `base_url`; `ANTHROPIC_AUTH_TOKEN` for `"codex"`, `"openrouter"` and `"zai"` accounts); the gateway forward leg reads it from that env map per request; the child receives only the dummy credential (`forge-gateway-unused`, the placeholder the gateway replaces upstream) in `ANTHROPIC_AUTH_TOKEN` plus the forced-empty API key and OAuth variable (see [Environment layering](#environment-layering)). Trimmed once at load.                                                                                                                                                                                                                                                                                                             |
| `base_url`      | string          | no       |         | The upstream base. Required for `"codex"`, `"openrouter"` and `"zai"`, and validated per provider. An `"anthropic"` account may omit it - the gateway constant is its upstream - or set it to reach an Anthropic-compatible endpoint.                                                                                                                                                                                      |
| `models`        | list of strings | yes      |         | The canonical model names the account serves. Selection and the route's model gate match against this list; an empty list fails the load (`AccountModelsRequired`).                                                                                                                                                                                                                                                      |
| `model_slugs`   | table           | no       | `{}`    | Canonical name -> upstream spelling, only where they differ. Every slug key must be in `models`, or the load fails (`AccountSlugUndeclared`).                                                                                                                                                                                                                                                                            |
| `model_aliases` | table           | no       | `{}`    | Written as `[accounts.model_aliases]`. Canonical name -> the other names a request may arrive under for that model. Every key must be in `models`, or the load fails (`AccountAliasUndeclared`); an empty list fails (`AccountAliasEmpty`); an alias names one model, so two models sharing one alias fails the load (`AccountAliasDuplicated`).                                                                                |
| `env`           | table           | no       | `{}`    | Written as `[accounts.env]`. Provider-behaviour extras only - timeouts, context caps, fallback switches. Gateway keys (`ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY`) declared here or in the global `[env]` layer are dropped at load and warned about: the flat `base_url` and `token` keys own them, and forge reads the account's endpoint and credential from those. |

All accounts share one `claude` config directory, so MCP servers,
plugins and settings are declared once for every account; what varies
per account is exactly the flat block above.

`model_aliases` covers the case where the name the gateway sees is not
the name you configured. Long-context models are the usual reason: the
`claude` CLI is handed `claude-opus-5[1m]`, and the request body it
then sends carries the plain `claude-opus-5`. Matching the body's model
against `models` alone would refuse that request, so the plain spelling
is declared as an alias of the marker. A request naming any member of a
model's set - the declared name or any alias of it - matches the
account, so one account serves both spellings. forge never interprets
the names; an alias is matched as data.

`provider` has no default. Accounts that omit it are named together in
one load error listing the accepted values, so a first run does not
surface them one restart at a time. Silence is the dangerous answer
here: a mislabelled account probes the wrong endpoint and then cannot
reach a usable state, which stops forge starting.

The line has to sit above the account's `[accounts.env]` table. TOML
scopes every key after a table header into that table, so a `provider`
written below one is read as an environment variable and the account
still counts as missing it.

`"anthropic"` accounts may omit `base_url`: the gateway constant is
their upstream. They may also set one, to reach an Anthropic-compatible
endpoint that serves `/v1/messages` on the same wire, such as a local
proxy. The gateway forwards the session's child traffic there and
attaches the account's flat `token` as the bearer; the provider keeps
its Anthropic semantics, and only the host changes. Usage is the one
difference: the unified windows ride the official host alone, so an
account with its own `base_url` is not probed at all and draws no
usage windows. The skip is keyed on `base_url` alone: whether or not
the endpoint would serve the unified headers, forge never asks it to.
`"codex"`, `"openrouter"` and `"zai"` require `base_url`, and an
account declaring any of them without one fails the load naming the
account and the missing key.

For `"openrouter"` the base url must be the API root, `https://openrouter.ai/api`,
and an account whose base does not end in `/api` fails the load. The
bare host is the trap worth naming: forge probes `{base}/v1/key`, and
`https://openrouter.ai/v1/key` answers `200` with a web page rather than
a `404`, so nothing downstream could tell it apart from a real reply.

The split is billing, not auth. `"codex"` is a base-url account whose
proxy serves the same windowed body Anthropic does, so it reads as a
subscription with rolling windows. `"zai"` is a subscription too: its
usage is probed at the monitor host derived from the base url's host
root and read as rolling 5-hour and weekly credit windows. `"openrouter"`
is pay-per-token: there is no window, so its usage is money spent over
a period rather than a percentage of a plan. A key may carry a spending
cap set from the provider's dashboard, and where it does forge reads the
spend against it as a percentage too; an uncapped key has no
denominator, and forge says so rather than showing an empty bar.

Unknown keys in an `[[accounts]]` block are rejected, so a near-miss
like `providers` fails the load instead of loading and doing nothing.

### Creating an account

A new account is created through `settings__set`, not by editing the
file: one held write that fills the account's required keys together,
using the concrete paths `accounts.<name>.display_name`, `.provider`,
`.token` and `.models`, plus `.base_url` where the provider needs it and
any optional `.model_slugs.*`, `.model_aliases.*` or `.env.*`.
`display_name` must equal the `<name>` segment, a new account's name may
not extend another account's (`accounts.Stargate.env.*` beside a
declared `Stargate` also reads as `Stargate`'s own env keys, so that
batch is refused), and a batch missing a required key is refused before
anyone is asked.

The account serves no session until an org lists it. It still loads, is
probed for usage, and appears in the account pool while unlisted. The
same write can list it: include `orgs.<org>.accounts` with the new name
appended to the org's current names, or `orgs.<org>.fallback_accounts`.
That key is replaced whole, so a list naming only the new account
detaches every other account the org had. One save, one approval, and
the running forge reloads the new account as soon as the write lands.

The approval card shows every key and both values, except the token,
which the card draws as `<masked>`.

To remove a declared account, see Removing an account below.

### Removing an account

A declared account is removed through `settings__unset`, not by editing the
file: unset the account's whole entry path `accounts.<display_name>`, the
instance name `settings__index` lists. One held write removes the whole
`[[accounts]]` table - `display_name`, `provider`, `base_url`, `token`,
`models`, `model_slugs`, `model_aliases` and `env` - and drops the name from
every org's `accounts` and `fallback_accounts` list that names it. The
approval card shows the removed record (`token` and the gateway credential
env keys in its `env` table - `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`,
`ANTHROPIC_API_KEY` - as `<masked>`; `ANTHROPIC_BASE_URL` is not a credential
and is drawn as it stands; the record is read from the file's own table, so a
gateway key the loader drops can still show on the card) and, for each org list
that names the account, its current and new names; an account no org lists gets
the removal row alone. Approving applies the whole save at once.

The save is refused before anyone is asked when an org's `accounts` list
would be left empty (the loader's "has an empty `accounts = []` list"), no
`[[accounts]]` would remain, a project's model would be served by no account
in its org, or the account's usage probe is still loading. Every account has
that boot loading state. An `anthropic` account with a `base_url` is not probed
at all and settles ready without a request; every other account's probe settles
ready or bailed, so retry once the state settles. A path that reads as both one
account's entry and another account's key - `accounts.Qwen4.token` while
accounts `Qwen4` and `Qwen4.token` are both declared - is refused the same way,
naming both readings; rename one of the colliding accounts first.

A removed account is retired in the running pool rather than dropped: a
session already bound to it keeps working on the models it declared, no new
selection is placed on it, and usage probes follow the new set. Model tables
(`[models."<name>"]`) are not removed with the account; clear their keys
with `settings__unset` when no other account serves them.

## `[env]`

A flat table of string keys to string values, stamped onto every
spawned agent subprocess. Absent means empty.

```toml
[env]
CLAUDE_CODE_AUTO_COMPACT_WINDOW = "950000"
```

## `[models."<name>"]`

Optional per-model tables, keyed by a model name. The six spawn
parameters are `auto_compact_window`, `max_output_tokens`,
`max_context_tokens`, `effort`, `max_thinking_tokens` and
`disable_thinking`; each is read by the exact spelling a project's
`model` pins, so one entry serves every project pinned to that model, and
an entry that sets any of these keys under a model no project pins warns
at boot (`model_parameters_unpinned`) because nothing reads them; the
`provider` block is read by the model spelling in the request body first,
then by the account's declared model name that spelling resolves to. When
non-empty tables exist under both,
the body's spelling wins; an empty body-spelling table does not shadow
the declared-name block. The block applies only when the serving account declares
the model, directly or through an alias. The token and thinking
parameters stamp nothing when absent, so the engine's own resolution
stands. Forge builds a session's launch settings from
`<config_dir>/settings.json` (where forge reads `effortLevel` and
`alwaysThinkingEnabled`), `<cwd>/.claude/settings.local.json` and
`$HOME/.claude.json`. `effort` is the exception: when the table leaves
`effort` unset, forge passes the engine an `--effort` flag carrying the
launch settings' `effortLevel` from `<config_dir>/settings.json` (default
`max`); an env layer naming `CLAUDE_CODE_EFFORT_LEVEL` is preferred by the
engine over that flag. An absent `provider` block sends no `provider`
object.
The keys are independent: a provider-only entry is read, and a parameter
without a block still stamps. A `provider` block no org-listed OpenRouter
account declares or aliases also warns at boot (`provider_block_unread`),
because no forward would read it: only an account an org names can bind
a session. A table with no keys is exempt: it sets nothing and sends
nothing, so it warns nothing.

| Key                   | Type    | Required | Default | Notes                                                                     |
| --------------------- | ------- | -------- | ------- | ------------------------------------------------------------------------- |
| `auto_compact_window` | integer | no       | unset   | The window, in tokens, the engine's auto-compaction triggers against. Stamped as `CLAUDE_CODE_AUTO_COMPACT_WINDOW`. |
| `max_output_tokens` | integer | no | unset | The output-token ceiling, stamped as `CLAUDE_CODE_MAX_OUTPUT_TOKENS`. |
| `max_context_tokens` | integer | no | unset | The context window in tokens, stamped as `CLAUDE_CODE_MAX_CONTEXT_TOKENS`. |
| `effort` | string | no | unset | One of `low`, `medium`, `high`, `xhigh`, `max`, stamped as `CLAUDE_CODE_EFFORT_LEVEL`. The hand-written `forge.toml` also accepts `extra_high` as a load-only alias that normalizes to `xhigh`; `settings__set` offers the five canonical levels only. |
| `max_thinking_tokens` | integer | no | unset | A positive thinking budget in tokens, stamped as `MAX_THINKING_TOKENS`; turns thinking on. Refused together with `disable_thinking = true`. |
| `disable_thinking` | boolean | no | unset | `true` stamps `CLAUDE_CODE_DISABLE_THINKING=1`; `false` or absent stamps nothing. |
| `provider`            | table   | no       | unset   | Written as `[models."<name>".provider]`. The model's OpenRouter provider-routing block, sent only on `"openrouter"` accounts. Its keys are listed under [Provider routing](#provider-routing). |

```toml
[models."deepseek-v4.1-flash"]
auto_compact_window = 983040
max_output_tokens = 32000
max_context_tokens = 1048576
effort = "high"
max_thinking_tokens = 16000

[models."deepseek-v4.1-flash".provider]
quantizations = ["fp8"]
allow_fallbacks = false
require_parameters = true
sort = "price"
order = ["deepinfra", "together"]
```

`auto_compact_window` is stamped onto the spawned child as
`CLAUDE_CODE_AUTO_COMPACT_WINDOW`. Set it below the model's real context,
leaving the compact query room to fit: compaction fires near a window's
top, and the compact request itself needs headroom beyond that for the
completion budget and the prompt it carries - a window allowed to reach
the model's context can fire a compact request the context cannot hold,
and the `claude` CLI exits with the session, which is what this key
keeps out of reach. The value is yours to pick because forge does not
know a model's real context: leaving a sixteenth of the context as
headroom (a 983040 window for a 1,048,576-token model) is measured to fit
with room over. An env layer that names
`CLAUDE_CODE_AUTO_COMPACT_WINDOW` itself replaces the table's value.

The remaining keys stamp their own variables: `max_output_tokens` as
`CLAUDE_CODE_MAX_OUTPUT_TOKENS`, `max_context_tokens` as
`CLAUDE_CODE_MAX_CONTEXT_TOKENS`, `effort` as `CLAUDE_CODE_EFFORT_LEVEL`,
`max_thinking_tokens` as `MAX_THINKING_TOKENS`, and `disable_thinking =
true` as `CLAUDE_CODE_DISABLE_THINKING=1`. They are stamped at a session's
spawn for the project's model, and among the six `[models]` variables an
env layer (`[env]`, `[accounts.env]` or the project's `env`) naming a
variable replaces the table's value, as `CLAUDE_CODE_AUTO_COMPACT_WINDOW`
does; the gateway's five carve-out keys (`ANTHROPIC_BASE_URL`,
`CLAUDE_CODE_API_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY`,
`CLAUDE_CODE_OAUTH_TOKEN`) override every layer, and the
project's `model` stamps `CLAUDE_CODE_SUBAGENT_MODEL` over any env layer, so
an env layer naming that variable is overwritten. Nothing is stamped for a token or
thinking key the table leaves unset, so the engine's own default stands.
`disable_thinking = false` stamps nothing because the variable is truthy
for `1`, `true`, `yes` and `on`, so absence and `false` both leave
`CLAUDE_CODE_DISABLE_THINKING` unstamped; the boolean exists to write the
not-disabled state explicitly beside `max_thinking_tokens` without
tripping the conflict rule below, and an env layer naming
`CLAUDE_CODE_DISABLE_THINKING` still wins. Thinking is off by default on
the `forge` engine (the built-in `claude-headless` port):
`max_thinking_tokens` is what turns it on (a budget), and
`alwaysThinkingEnabled` in `<config_dir>/settings.json` has no effect
there; the `cli` engine keeps the `claude` CLI's own behaviour. Effort is
the exception: when the table leaves `effort` unset, forge passes the
engine an `--effort` flag carrying the launch settings' `effortLevel` from
`<config_dir>/settings.json` (default `max`); an env layer naming
`CLAUDE_CODE_EFFORT_LEVEL` is preferred by the engine over that flag.
A running session's `/new` or `/resume` re-spawns on the same seat and
keeps its spawn env; close the session and start it again for an edit to
apply.

A value that is not a positive integer fails the load:
`models "name" in forge.toml ... sets auto_compact_window = 0, which is
not usable; it must name a positive window in tokens, so remove the key to
leave the engine's own resolution in place`.
`max_output_tokens`, `max_context_tokens` and `max_thinking_tokens` carry
their own messages: `models "name" in forge.toml ... sets max_output_tokens
= 0, which is not usable; it must name a positive output-token ceiling, so
remove the key to leave the engine's default in place`; `... sets
max_context_tokens = 0, which is not usable; it must name a positive
context window in tokens, so remove the key to leave the engine's default
in place`; `... sets max_thinking_tokens = 0, which is not usable; it must
name a positive thinking budget in tokens, so remove the key to leave
thinking at the engine's default`. An `effort` outside the accepted levels fails the load:
`models "name" in forge.toml ... sets effort = "brisk", which is not
usable; it must name one of low, medium, high, xhigh or max (extra_high is
accepted as an alias for xhigh), so remove the key to leave the launch
settings' effortLevel (default max) in place`. Setting `disable_thinking = true`
together with `max_thinking_tokens` fails: `models "name" in forge.toml ...
sets both max_thinking_tokens and disable_thinking = true, which contradict
each other; remove one of the two keys`. Unknown keys inside a
`[models."<name>"]` table are rejected, so a mistyped key fails the load
instead of quietly applying nothing.

### Provider routing

A model's `provider` table narrows which of OpenRouter's upstream hosts
may serve a request that names that model. The block rides the request as
OpenRouter's top-level `provider` object: forge splices it into the body
byte-level, the way it splices the model slug, so nothing else about the
request changes.

The block lives only here, on the model table; there is no account-level
form. It applies only when the account serving the request declares
`provider = "openrouter"` and declares the request's model, directly or
through an alias. The block is looked up by the model spelling in the
request body first, then by the account's declared model name that
spelling resolves to; when tables exist under both, the body's spelling
wins. The lookup always runs on the client's spelling, before the
account's upstream slug is spliced in, so a block keyed by the upstream
slug is never read: key the table by the name the client sends. A
`[models."<name>".provider]` table with no keys is allowed: it sets
nothing, sends nothing, does not shadow a block keyed by the account's
declared name, and may remain on disk. A forward on a non-OpenRouter
account is byte-identical to one with no `provider` block. Whatever the
provider, a bound session whose bound account does not declare the
request's model is refused with 503 before any forward, and a `/model`
change naming a model the bound account does not declare rebinds the
session to an account in the org that declares it, before the CLI's
first request for the new model reaches the gateway. A session's routing
segment is the `(org, project, session id)` triple its gateway binding is
keyed by, where the session id is the occupant's - the running session's
id, which `/new`, a `/resume` naming another id, or a handoff swaps. A
seat release or a respawn under a different session id (`/new`, a
`/resume` naming another id, or a handoff) closes the old segment: its
requests are refused until a fresh registration or respawn for that
triple clears the closed mark (the closed set keeps the 4096 most recent
marks and evicts the oldest), while a same-id `/resume` keeps it open. An
open segment with no bound account is unbound: rotation or a rate-limit
report (the CLI's `rate_limit_event` report or a capped usage probe) can
drop its binding, and its next request selects and binds an account. A
`/model` switch on an open unbound segment binds a declarer at switch
time. The rebind picks in three tiers: first what selection can
use - ready accounts before saturated
(the account's usage reading marks it rate-limited) before bailed (a
bailed account's probe failed - any error at boot, or an authentication
rejection or expired credential on a later poll; the last resort), in the
org's walk order (primary pins then
fallbacks), skipping retired, still-loading and cooling (a rate-limit cooldown
it is skipped during) accounts; failing that, the cooling declarer whose
cooldown ends soonest (ties keep walk order; a later-pinned account can thaw
first when its cooldown ends sooner); failing that, the first account in
the org's walk order that declares the model, whatever its loading state.
A model no account in the org declares leaves the binding where it was and
falls through to the gateway's 503. If the switch is refused or the CLI
rejects the model, the binding rolls back by a compare-and-swap on the
live binding: a switch from a bound account restores that account, while a
switch that bound an open unbound segment unbinds it again, leaving the
segment open and unbound. The rollback runs only while the live binding
still names the account the switch moved to, so a rotation or other writer
that moved or unbound the segment while the switch was pending leaves the
binding as that writer set it and the rollback is a no-op. A respawn
clears the pending rollback records for the segment it binds, and for the
segment it replaced when the id differs; this includes a same-id
`/resume` that keeps the segment open, so a late failure after a respawn
rolls nothing back. Overlapping switches - a second `/model` before the
first settles - are kept in order:
a failed switch restores its previous binding (or unbinds, when it bound
from unbound) unless a newer switch is still in flight, in which case that
newer record takes over the previous binding or unbound state and restores
or unbinds from it if it fails in turn; a chain whose switches all fail
ends on the binding before its earliest switch, or unbound when that
earliest switch bound from unbound. A newer switch naming a model the
bound account already declares leaves the binding where it is (`Kept`):
pending rollback records for other models are dropped, so those switches
no longer roll back, while a record for the same model is kept and still
restores on its failure; a chain whose pending record is dropped this way
ends on the live binding after the in-flight switch rather than the
binding before its earliest switch.

| Key                  | Type            | Notes                                                                    |
| -------------------- | --------------- | ------------------------------------------------------------------------ |
| `sort`               | string          | How the surviving hosts are ordered, such as `"price"`, `"throughput"` or `"latency"`. |
| `order`              | list of strings | Provider slugs to try in this order.                                      |
| `quantizations`      | list of strings | The precisions the request may be served at, such as `"fp8"`.             |
| `allow_fallbacks`    | bool            | `false` refuses any host outside the filtered set.                        |
| `require_parameters` | bool            | Only hosts that support every request parameter.                          |

Every key is optional, and only the keys set are sent: a block that sets
one key sends one key, and a model with no block sends no `provider`
object at all. OpenRouter ANDs the filters, so a host must match every
one that is set; `order` and `sort` order the survivors. With
`allow_fallbacks = false`, an empty survivor set is the router's error
rather than a fallback to an unfiltered host.

forge validates no values: `sort`, the provider slugs in `order` and the
quantizations pass through as written, and OpenRouter's router refuses a
value it does not know. An unknown key inside the table fails the load,
so a mistyped filter is refused instead of vanishing.

## `[handoff]`

When a session's context is nearly full, forge replaces it with a fresh
session that continues from a brief: the work carries on, and the
successor's transcript opens with that brief, drawn as the handoff
procedure. The trigger runs on by default, at the end of a turn, so a long
session stops before its first compaction rather than after it.

| Key                 | Type    | Default | Notes                                                                                     |
| ------------------- | ------- | ------- | ----------------------------------------------------------------------------------------- |
| `enabled`           | boolean | `true`  | `false` turns the automatic trigger off. `/forge-handoff` still works by hand.                  |
| `at_percent`        | integer | `85`    | The share of the CLI's effective context window at which the handoff fires, from 1 to 100. |
| `after_compactions` | integer | `1`     | The compaction count the backstop fires at, when a single turn crossed the window first.   |

```toml
[handoff]
enabled = true
at_percent = 85
after_compactions = 1
```

An absent table is exactly the defaults above. `at_percent` is a share
rather than a token count because the denominator is the CLI's own
`ContextUsage.max_tokens`, which already reflects the model and any
lowered `auto_compact_window` - 85% of a 200k window is 170k, and 85% of
a 1M window is 870k, which is the same rule at a different limit.

The compaction count is a backstop, not the trigger: a turn that crosses
the window before it ends compacts first, and the count is what hands
that session over at the next turn boundary. A session that reaches two
compactions is the alarm the handoff record exists for.

A project can carry its own table, and every key is optional - it sets the
one it disagrees on and inherits the rest:

```toml
[[orgs.projects]]
name = "companies"
path = "~/Projects/companies"
# this project's sessions run unattended for days; let them finish
[orgs.projects.handoff]
enabled = false
```

A share outside 1..100 fails the load:
`the handoff table at the top level in forge.toml ... sets at_percent =
0, which is not usable; it must name a share of the context window
between 1 and 100`. So does `after_compactions = 0`, which would swap the
seat on every turn. A project's refusal names the project rather than the
top level. Unknown keys inside a `[handoff]` table are rejected.

## Per-project keys (inside `[[orgs.projects]]`)

The per-project settings live directly on each `[[orgs.projects]]`
entry, beside `name` and `path`. The entry rejects
unknown fields, so a mistyped key fails the load loudly instead of
quietly applying nothing.

| Key               | Type    | Default | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| ----------------- | ------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `connector`       | string  | none    | The project's outward connector: `"github"` lets the board check a row's pull-request links through `gh` from the project's own repository, caching each state and CI verdict with its timestamp. A completion resting on a stale or failed check is refused. Absent keeps the board self-contained - no PR is asked for and nothing is fetched - and an unknown value fails the load naming the key. |
| `env`             | table   | `{}`    | Written as `[orgs.projects.env]` directly under the entry, or inline as `env = { ... }`. The block form attaches to the MOST RECENT `[[orgs.projects]]` header - place it directly under its own entry, before the next header, or it lands on a different project.                                                                                                                                                                                                                                                                                                            |
| `env_file`        | string  | none    | Path to a `KEY=value` file whose entries join this project's env.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `max_threads`     | integer | `2`     | Cap on this project's concurrently live dynamic threads. The count is per project: threads live in other projects neither consume this project's budget nor raise its cap. A thread between heal attempts still holds its slot until its heal gives up. A spawn over the cap errors instead of queuing; despawning a thread frees its slot. Threads restored by the boot or orchestrator-reconnect respawn of persisted rows are exempt, but still count toward the cap once live. `0` disables dynamic spawns for the project. |
| `permission_mode` | string  | `auto`  | Stamps the CLI's permission mode onto every session this project spawns, overriding the session default. Absent means `auto`, not the session default, so a project's sessions run one mode however its org's accounts rotate.                                                                                                                                                                                                                                                                                                                                                 |
| `model` | string | | The project's model. Forge passes it to the engine as the session model and fills `CLAUDE_CODE_SUBAGENT_MODEL` at spawn over any env layer; it is the session default a `/model` change overrides. Must be declared by at least one account in the org, or the load fails - a model no account serves would otherwise stamp every session's model and 503 its first request. Required: the walk that picks a session's account matches on the model an account serves, so a project without one is refused at spawn. A `/model` change naming a model the bound account does not declare rebinds the session's gateway binding to an account in the org that declares it (a session's routing segment is the `(org, project, session id)` triple its binding is keyed by, where the session id is the occupant's - the running session's id, which `/new`, a `/resume` naming another id, or a handoff swaps; a seat release or a respawn under a different session id (`/new`, a `/resume` naming another id, or a handoff) closes the old segment: its requests are refused until a fresh registration or respawn for that triple clears the closed mark (the closed set keeps the 4096 most recent marks and evicts the oldest), while a same-id `/resume` keeps it open; an open segment with no bound account is unbound, selecting and binding one on its next request, and the switch binds a declarer at switch time): what selection can use first (ready accounts before saturated, where the account's usage reading marks it rate-limited, before bailed, where its probe failed (any error at boot, or an authentication rejection or expired credential on a later poll) and it is the last resort, in the org's walk order of primary pins then fallbacks, skipping retired, still-loading and cooling accounts, cooling being a rate-limit cooldown it is skipped during), else the cooling declarer whose cooldown ends soonest (ties keep walk order; a later-pinned account can thaw first when its cooldown ends sooner), else the first account in the org's walk order that declares the model whatever its loading state; a model no account in the org declares leaves the binding where it was and falls through to the gateway's 503. If the switch is refused or the CLI rejects the model, the binding rolls back by a compare-and-swap on the live binding: a switch from a bound account restores that account, and a switch that bound an open unbound segment unbinds it again, leaving the segment open and unbound; the rollback runs only while the live binding still names the account the switch moved to, so a rotation or other writer that moved or unbound the segment while the switch was pending leaves the binding as that writer set it and the rollback is a no-op. A respawn clears the pending rollback records for the segment it binds, and for the segment it replaced when the id differs; this includes a same-id `/resume` that keeps the segment open, so a late failure after a respawn rolls nothing back. Overlapping switches (a second `/model` before the first settles) are kept in order, and a failed switch restores its previous binding (or unbinds, when it bound from unbound) unless a newer switch is still in flight, in which case that newer record takes over the previous binding or unbound state and restores or unbinds from it if it fails in turn, so a chain whose switches all fail ends on the binding before its earliest switch, or unbound when that earliest switch bound from unbound. A newer switch naming a model the bound account already declares leaves the binding where it is (`Kept`): pending rollback records for other models are dropped, so those switches no longer roll back, while a record for the same model is kept and still restores on its failure; a chain whose pending record is dropped this way ends on the live binding after the in-flight switch rather than the binding before its earliest switch. |
| `document_roots`  | array   | `[]`    | Extra roots the document read accepts beyond the session's own tree and the seat's documents root (the root remembered from its launch stamp, the directory its session prompt named, else the project's live derived documents directory `<config_dir>/projects/<project key>/documents` when the config directory is absolute; a relative `$CLAUDE_CONFIG_DIR` yields no derived documents directory), so a project's documents can live outside its repo (a vault, a shared spec directory). Each entry is an absolute path, `~` or a `~/` path; a relative one fails the load. |
| `handoff`         | table   | none    | Written as `[orgs.projects.handoff]` under its own entry. Sets this project's handoff trigger; every key is optional and falls back to the top-level `[handoff]` section above. |
| `browser_profile` | string  | the org's | The browser profile's name inside this project's org: a project setting `work` under `Busytools` drives `Busytools/work`. Absent keeps the org's, and a bad name fails the load naming the key and the value. |
| `engine`          | string  | the org's | The engine this project's sessions launch on unless a thread's own record names one or the spawn states one: `"forge"` (the certified `claude-headless` port, the built-in) or `"cli"` (the `claude` CLI). Absent keeps the org's, and with neither set `forge` runs. An unknown value fails the load naming the key and the accepted values. See [The engine](#the-engine). |
| `slack`           | table   | the org's | Written as `[orgs.projects.slack]` with `workspace = "<label>"`: the `[[slack]]` this project's sessions act in. Absent keeps the org's binding. |

`permission_mode` stamps a permission mode onto every session the
project spawns, overriding the launcher's per-session default. A project
that does not set the key gets `auto` stamped rather than the launcher
default, so its sessions run one mode consistently however the org's
accounts rotate. The accepted values are the CLI's mode names,
`"default"`, `"acceptEdits"`, `"plan"`, `"dontAsk"`, `"auto"` and
`"bypassPermissions"`, plus the legacy aliases `"ask"`, `"deny"`,
`"accept_edits"`, `"dont_ask"` and `"bypass_permissions"`; anything else
fails the load listing them. The mode the session actually runs is what
the CLI reports back on connect, and the `/mode` picker offers
`bypassPermissions` only on sessions launched into it; the CLI refuses a
mid-session switch to bypass.

### `document_roots`

```toml
[[orgs.projects]]
name = "companies"
path = "~/Projects/companies"
document_roots = ["~/Madness"]
```

Extra roots the document read accepts beyond the session's own tree and
the seat's documents root, so a project's documents can live outside its
repo. The `documents__hand_off` tool, the viewer's document read and the
tree review placement all admit the seat's tree, the seat's documents root
and the project's configured roots; the file-index walk does not, because
it lists the session's tree.

**The seat's documents root is admitted alongside these roots and the
seat's own tree.** A seat resolves its documents root as the root
remembered from its launch stamp when present - the directory its session
prompt named - and otherwise as the project's live derived documents
directory, `<config_dir>/projects/<project key>/documents`, whenever
`<config_dir>` is absolute. For every loaded project that derived directory
is the same per-project directory that holds the project's transcripts and
memory, so a fresh install needs no `document_roots` entry. A project's
launch stamp derives its root from the live project key, and the root is
remembered for the seat at the launch commit, so a stamped seat keeps
admitting the root its prompt named even when a dangling symlink target
appears mid-session and moves the live derived root; a respawn stamps and
remembers the root for the new prompt. A relative `$CLAUDE_CONFIG_DIR` is
accepted as written but names no absolute directory, so it yields no
derived documents directory: no documents root is stamped into the
session's system prompt or admitted to the read, and only the session's
tree and any configured `document_roots` remain. With an absolute
`<config_dir>`, a relative path resolves under the session's tree first
and then under the seat's documents root: a path that misses under the
session tree falls back to that documents root, while an absolute path
under it is admitted like one under a configured root. Configured roots
still add extra roots beside the seat's documents root.

The `<project key>` in that path is the CLI's sanitized project-path
directory name, not a forge.toml project key and not the project's `name`
in `[[orgs.projects]]`: the path's longest existing ancestor canonicalized
with the still-missing tail appended lexically normalized (`.` dropped, `..`
resolved against the preceding remainder component and never past the
canonical ancestor), so a project path that does not exist yet still keys on
its real ancestor - `/tmp/newproj` on macOS, where `/tmp` resolves to
`/private/tmp`, becomes `-private-tmp-newproj` - then NFC-normalized, with
every character that is not an ASCII letter or digit replaced by `-` and a
form over 200 characters truncated to 200 and suffixed `-<hash>` (so
`/Users/me/Projects/companies` becomes `-Users-me-Projects-companies`). It
names the same per-project directory under `<config_dir>/projects/` that
holds the project's transcripts and memory.

The check canonicalizes both sides and resolves symlinks before
comparing, so a symlink whose target exists and sits out of every root
refuses like any other escape - a dangling one reports the document
missing, exactly as it does in-tree - and a path inside a root reads
exactly as an in-tree path does. A path outside the tree and outside
every root keeps the refusal it always had: `the path resolves outside
the session's tree: <path>`.

Each entry is an absolute path, `~` (your home directory) or a `~/`
path. Anything else fails the load naming the key and the entry:
`project 'companies' in forge.toml at ... sets document_roots entry
'Madness', which is not absolute; every entry must be an absolute path,
~ or start with ~/`, because a relative root would resolve against
whatever directory the read happened in.

### `env_file`

The file is parsed as `KEY=value` lines. Blank lines and lines starting
with `#` are skipped. One matching pair of surrounding single or double
quotes is stripped from the value; an unmatched quote stays part of the
value.

Failures here are non-fatal and warn rather than refusing to boot:

- A relative path is skipped entirely. Only absolute or `~/` paths are
  read, because a relative path would resolve differently depending on
  where forge was launched from.
- A missing or unreadable file contributes no keys.
- A line with no `=` is skipped; the rest of the file still applies.

The inline `env` table on the project entry wins over `env_file` per key.

## `[gateway]`

The inference listener that spawns resolving to a project are pointed
at.

| Key                      | Type    | Default | Notes                                                                                                                                                                                                                                                                                                                                                                                                        |
| ------------------------ | ------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `port`                   | integer | `8787`  | The port the gateway's listener binds on `127.0.0.1`. There is no fallback to an OS-assigned port: if the port is taken, the gateway fails to start and preflight stays shut, because every session's base URL names this port and a silent drift would point children at an address nothing serves. `0` fails the load outright (`GatewayPortInvalid`) for the same reason - it reads as "pick one for me". |
| `streak_count`           | integer | `5`     | How many consecutive 429s from one account fire a rotation. `0` fails the load outright (`GatewayRotationInvalid`) - it would silently disable the streak.                                                                                                                                                                                                                                                   |
| `streak_window_secs`     | integer | `60`    | The window the 429 streak is counted over, in seconds. `0` fails the load outright (`GatewayRotationInvalid`).                                                                                                                                                                                                                                                                                               |
| `no_reset_cooldown_secs` | integer | `60`    | The cooldown applied when neither the failing response nor the account's own usage probe reports a reset time, in seconds. `0` fails the load outright (`GatewayRotationInvalid`).                                                                                                                                                                                                                           |

## Environment layering

Three layers merge per key, narrowest winning:

```
[env]  <  [accounts.env]  <  [[orgs.projects]] env
```

A project's env block attaches to the most recent `[[orgs.projects]]`
header - place it directly under its own entry.

The global and account layers merge at load. The project layer is
applied at spawn rather than earlier, because one account serves many
projects and merging sooner would leak one project's keys into every
other project on that account.

One carve-out applies to project spawns: after those layers compose,
the gateway re-stamps five keys over the result - `ANTHROPIC_BASE_URL`
(the listener with the session's routing segments), the
`CLAUDE_CODE_API_BASE_URL` slot, `ANTHROPIC_AUTH_TOKEN` (the dummy
credential, for every provider: the account's real credential stays in
the account's resolved env map the forward leg reads - `ANTHROPIC_AUTH_TOKEN` for
`"codex"`, `"openrouter"` and `"zai"` accounts, `CLAUDE_CODE_OAUTH_TOKEN`
for `"anthropic"` accounts whether or not they set `base_url` - and the
child's env receives only the dummy in `ANTHROPIC_AUTH_TOKEN`, with the
resolved env map's copy of that variable dropped from the child's env and
replaced by the dummy), `ANTHROPIC_API_KEY` (forced
empty), and `CLAUDE_CODE_OAUTH_TOKEN`
(forced empty so an inherited value from the server environment cannot
reach the child) - so no layer can point a child away from the listener
while it holds only the dummy credential.

Every child process a session spawns - a script that runs a nested `claude -p`, for example - inherits that gateway binding, `ANTHROPIC_BASE_URL=http://127.0.0.1:<port>/<org>/<project>/<session-id>` (`<port>` is the `[gateway]` `port` key, `<org>` and `<project>` are the `forge.toml` names, and `<session-id>` is the running occupant's session id), and so reaches the gateway as the account the session is bound to. That account serves only the models its `models` list declares, or names through `model_aliases`: a request for any other model is refused with a 503 and nothing forwarded, logged as a `gateway_bound_model_undeclared` warning naming the account, session and model, and a script that retries on that refusal loops. A nested CLI must therefore be given a model the bound account declares - `--model <name>`, or `ANTHROPIC_MODEL` in its environment - rather than its own default. Unsetting `ANTHROPIC_BASE_URL` does not work: without the binding the child has no credential the CLI accepts, and it answers "Not logged in".

One key is reserved by forge: `CLAUDE_CONFIG_DIR`. Setting it in any
env layer overrides forge's own stamp. The value still applies, since
`forge.toml` is treated as trusted, but forge logs a warning naming the
key.

A base-url account's endpoint and credential are its flat `base_url`
and `token` keys, mapped onto the CLI's variable names at load.
`[accounts.env]` carries only provider-behaviour extras - timeouts,
context caps, fallback switches. A base-url or credential key declared
in an env layer is dropped at load, so it can reach neither the child
nor the pool the usage probe and the forward leg read: the flat keys
own them. Setting `ANTHROPIC_BASE_URL` or `ANTHROPIC_AUTH_TOKEN` at the
_project_ layer instead desynchronises forge's own accounting, because
the usage probe, plan detection and the account pool all read the
account's resolved env map.

An `"anthropic"` account's flat `token` - minted by
`claude setup-token` - is its credential. The usage endpoint
refuses setup tokens (they lack the `user:profile` scope), so a valid
token is probed with a minimal billed messages call instead - its
response headers carry the 5-hour and 7-day usage windows
at roughly nine tokens per account per
usage poll; a rejected token renders as an auth failure whose repair
is a re-mint. A replaced token is read by the next probe and reaches a
running session on its next request.

Only key names, never values, are recorded in forge's per-spawn log
line. These tables hold tokens.

## Notifications

Notifications are the client's own: a windowed client raises them
through its host (a system banner, a dock badge, whatever the platform
does), and there is no `forge.toml` key for any of it. The server
raises nothing itself - it has no window to put a banner on.

On macOS the first alert after install raises the system's notification
permission prompt, and the OS drops that notification while the prompt
is up. So the first ask from a fresh install is silent, and every later
alert arrives normally.

A browser tab has no host process of its own, so the page asks the
browser for its notification permission from the first click or keypress
after an ask arrives - Firefox and Safari refuse a request made without
one. A refusal is respected silently and never retried, and a page the
browser offers no notifications to (an insecure origin, or a browser
without the API) stays silent the same way. Either way the answer is
outside forge: the browser's own site settings for the address the
client is served from, or that address being https or `localhost`.

There is no `[ui]` section either: the spinner and repaint keys the
terminal drew with retired with the terminal crate, and no key replaced
them. A `forge.toml` still carrying the section fails the load as an
unknown section; see the list under "Unknown keys".

## `[dictate]`

Optional. Absent means dictation is off, which is also what an explicit
`enabled = false` means.

| Key                   | Type    | Default            | Notes                                                                                                                                                                                                                                           |
| --------------------- | ------- | ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `enabled`             | boolean | `false`            | Off unless asked for. Turning it on costs a 3.07 GB model download the first time and holds about 1.8 GB of resident memory for the run.                                                                                                        |
| `models_dir`          | string  | platform cache dir | Where the model files live. `~` is expanded.                                                                                                                                                                                                    |
| `transcribe_model`    | string  | none               | The model the transcribing role runs, by the runtime's own variant name. Absent runs the compiled default.                                                                                                                                      |
| `cleanup_model`       | string  | none               | The same for the cleanup role. Inert while `normalizer = false`.                                                                                                                                                                                |
| `language`            | string  | autodetect         | Spoken language hint.                                                                                                                                                                                                                           |
| `normalizer`          | boolean | `true`             | Rewrite recognition output into clean text. Off halves the download and skips a pass per utterance.                                                                                                                                             |
| `max_capture_minutes` | integer | `30`               | Upper bound on one recording. A capture reserves memory eagerly, about 110 MiB at the default.                                                                                                                                                  |
| `chunk_tokens`        | integer | `400`              | Most transcript tokens one cleanup chunk may hold. The default is measured against the shipped cleanup model; set it for a different model that starts looping sooner. `0` is refused (`chunk_tokens must be at least 1`).                     |
| `bind`                | string  | `right_cmd`        | The push-to-talk key: `right_cmd`, `left_cmd` or `off`. On Linux and Windows the cmd equivalent is the right/left Control key.                                                                                                                  |
| `mode`                | string  | `auto`             | How press/release maps onto recording: `auto` infers from timing (a quick tap toggles, a hold transcribes on release), `toggle` starts on a press and stops on the next press, `hold` records while held and always transcribes on release.     |
| `styling`             | string  | `semi_formal`      | The register a take's cleanup rewrites into: `casual`, `semi_casual`, `semi_formal` or `formal`. A client reads this as the value its panel starts on and resets to.                                                                            |
| `structure`           | string  | `prose`            | Whether the cleanup may return a bulleted list: `prose` or `lists`.                                                                                                                                                                             |
| `context`             | string  | `general`          | What the words are being written for: `general` or `email`. `email` may return multi-line text.                                                                                                                                                 |

An unrecognised key here fails the load rather than being ignored: a
mistyped `models_dir` would otherwise fetch three gigabytes to the
wrong volume with nothing said about it.

The models live where forge runs; the microphone is wherever the reader
is: a client captures on its own machine and streams the audio to forge,
where the pipeline recognises it. `styling`, `structure` and `context`
are defaults rather than state: they reach every client in the greeting,
and a client that captures holds the values in force itself, per seat, so
its panel's reset row returns to these.

With `enabled = true`, forge fetches, verifies and loads the models on
the preflight screen before forge hands over. A first run
downloads 3.07 GB, resumable and SHA-256 verified; a later run re-hashes
only a file that has changed since its digest was recorded, about a
second for the pair, and checks an unchanged one with a stat. Then the
weights load. Pressing `esc` during a download keeps what has landed
and quits.

**A role's model is resolved fresh each boot**: the
`transcribe_model` / `cleanup_model` key when set, else the compiled default
for this binary. Nothing on this machine overrides either: removing the key
returns the role to the compiled default.

**A key names a variant, not a path** (`granite-speech-5.0-470m-turboctc`):
this file syncs across machines and a path is per-machine. The variant
resolves through the machine's installed models first - a local file, no
network - and then through the runtime's catalogue, whose per-model doc
carries the download URL. A variant that resolves through neither fails the
boot, naming the key and the variant:

    [dictate] transcribe_model names granite-470m, which is neither an installed model nor a catalogue entry

A variant that resolves but is not on disk yet is fetched by the boot
preflight, the way the compiled defaults already are, and records as
installed.

**A key pins the role**: the runtime cannot change it, and no client can
switch it - changing what a role runs means editing this file, then
restarting forge. In this repository the monthly `model-portfolio-review`
skill (the repository's maintainer workflow, not shipped in an install)
writes the key on the maintainer's word. The models page is a read-only
status view and offers no install or activation for any role.

**Upgrading to v1.2.41 or later drops three retired tables.** The first
boot of such a build permanently removes the `dictate_active`,
`bench_results` and `speaking_bench_results` tables from forge's state store
- the machine-local redb database described under
[Config versus state](#config-versus-state) - and copies nothing out. (A
store last run before v1.2.31 also runs v1.2.31's earlier retired-table drop
on the same boot, removing `dynamic_workers`, `model_catalog` and
`settings`.) `dictate_active` held each role's last runtime pick: the model
last activated for a role no config key pins, from v1.2.40's models page or
the dictation panel (a config key already won over the pick in v1.2.40), and
the other two held the results saved by v1.2.40's server-side benchmarks -
the models page's dictation benchmark and its speaking-loop benchmark; none
of that can be restored. The migration records its marker, so only that
first boot drops the tables: tables a v1.2.40 server re-creates under those
names after a rollback are left unread on a later v1.2.41 boot. A v1.2.40
server still starts on the same store - it reads a missing table as empty -
so a rollback works, with the roles falling back to their config key or the
compiled default and the bench results gone. The installed model records
and files are kept; those three dictate tables are the only ones this pass
drops.

**Rolling back from v1.2.41 is manual.** The desktop app's launch update
check and the phone's update link offer only a newer release, and the web
image's poller follows the latest release's manifest, so none of the three
rolls back by itself. A v1.2.41 client left against a v1.2.40 server warns
about the skew and keeps working, so the client steps below are optional -
do them only to match the server. To roll back: in a forge checkout run
`git checkout v1.2.40` and `./scripts/install.sh` to build and install that
server (`just install` runs `scripts/require-main.sh`, which refuses a
detached tag or any branch other than `main`), restart forge, and return
the checkout to main with `git checkout main`. For the desktop app, quit
it, replace `/Applications/forge.app` with the `forge.app` unpacked from
the v1.2.40 GitHub release's `forge.app.tar.gz`, and do not click the
newer-release update offer the app shows again at its next launch (the
header's `↑ v... available` button). For the web image, run
`ghcr.io/busytools/forge-web:v1.2.40` with `FORGE_LATEST_URL` set to the
v1.2.40 release's own manifest
(`https://github.com/busytools/forge/releases/download/v1.2.40/latest.json`),
so its poller serves and keeps the v1.2.40 web archive
(`forge-web-1.2.40.tar.gz`) instead of flipping the served volume
(`/srv/forge-web`, whose `current` symlink nginx serves) back to the latest
release. Where the Android client is used, uninstall the v1.2.41 app
(`adb uninstall dev.vedhavyas.forge`) and install that release's
`forge-1.2.40-arm64.apk` (Android refuses a lower version over an installed
higher one).

**The feeds.** The transcribe feed is the transcribe.cpp catalogue - the ASR
variants with their sizes, licences, and measured speed and error; the
cleanup feed is the Hugging Face cleanup listing - the llama.cpp normalizer
quants and their download counts. "The feed" on its own means the transcribe
feed. The server holds both listings together as its catalogue, and a model
joins it when an entry in either listing names the same file; one neither
carries is not in it. A cleanup entry carries no speed measurement, so a
joined cleanup row draws languages only.

The compiled model files themselves are not configurable. Each carries a
URL, a byte length and a digest, and a hand-edited one is a file nothing
can verify. A model named by the keys above is checked instead by its resolved spec's
declared byte length and, where that spec carries one, its declared sha256 -
the cleanup feed's published digest when the boot resolves the model from
that feed on the first fetch - and by the engine's own load after that; a
role resolved from its installed record (the store's row recording the
download) has no digest to check, and the transcribe feed's files publish
none. Nothing forge prints calls one verified.

## `[tts]`

Optional. Absent means the speaking role is off, which is also what an
explicit `enabled = false` means; the `voice__say` tool stays declared in
every built-in-engine session's tool catalogue in both cases and refuses
at call time. It is the other direction of the voice area `[dictate]`
opens: a take becomes text, and a reply becomes speech.

| Key                     | Type    | Default            | Notes                                                                                                                                                                                                                                                |
| ----------------------- | ------- | ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `enabled`               | boolean | `false`            | Off unless asked for. Turning it on makes the speaking role available; the active model installs at boot when it is missing, as `[dictate]`'s does.                                                                                                    |
| `models_dir`            | string  | platform cache dir | Where the installed files live. `~` is expanded.                                                                                                                                                                                                       |
| `speaking_model`        | string  | `hexgrad/Kokoro-82M` | The model the speaking role runs: `hexgrad/Kokoro-82M` or one of its ONNX variants (`kokoro-82m-fp32`, `kokoro-82m-fp16`, `kokoro-82m-int8`). Absent runs the compiled default, `kokoro-82m-int8`. An unknown name fails the load: `[tts] speaking_model names <name>, which is not a known model`. |
| `voice`                 | string  | `af_heart`         | The voice every reply renders in. An id that is not installed is refused by name: `voice <id> is not installed`.                                                                                                                                      |
| `max_utterance_seconds` | integer | `120`              | Upper bound on one `voice__say`'s text, not on one sentence.                                                                                                                                                                                           |

An unrecognised key here fails the load, as one in `[dictate]` does: a
mistyped `models_dir` would otherwise leave the engine looking in a
directory that has no model, and the failure would surface at the boot
prewarm rather than when the key is saved.

The speaking model is Kokoro-82M, published by hexgrad as
`hexgrad/Kokoro-82M`. forge installs the ONNX export that
`onnx-community/Kokoro-82M-v1.0-ONNX` publishes, pinned to the revision the
install reads: one ONNX file plus the style files for the model's 54 named
voices. The weights are Apache-2.0. The compiled default is the int8
export (`kokoro-82m-int8`). The dev-only speaking-loop bench (`just
voice-sweep`, run by the monthly `model-portfolio-review` skill) scores a
candidate variant over the bundled public corpus against the live dictation
pair for round-trip word error, first audio, real time factor and the peak
resident set above its own baseline; its results land in
`voice-results.json` under the bench cache, and the models page draws only
the model in use.

Rendering is in process: forge runs the ONNX session through `ort` and the
G2P pipeline through Misaki with its bundled espeak-ng. Kokoro renders a
whole clip rather than streaming inside one, so a `say` is split into
sentences and each sentence's audio arrives when it finishes rendering. The
output is 24 kHz mono 16-bit, Kokoro's own rate, and a model whose rate
differed would be resampled once in the engine.

**The model installs at boot when the active variant is missing**, the
same way `[dictate]`'s preflight fetches its own. A boot install never
blocks the start: a failed fetch or digest mismatch is warned and left for
the next boot, and a failed load is retried by the first `say`. Every file
is fetched at one pinned revision and checked against the LFS sha256 the Hub
publishes; a digest that disagrees leaves nothing behind. The engine checks
the whole set again before it loads it, so a truncated or substituted file
is refused by name. The engine loads once at boot when `[tts]` is on and
stays resident for the process's life.

## `[huggingface]`

Optional. The token a gated repository needs.

| Key     | Type   | Required | Notes                                                                                                                                                                                                                          |
| ------- | ------ | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `token` | string | no       | Sent as a bearer token on every Hub read the speaking model's install makes. The speaking model's own repository is open, so an unset token changes nothing; the key exists for a gated repository.                            |

An unrecognised key here fails the load, as one in `[tts]` does.

## `[gotify]`

Optional. Absent means the Gotify integration stays dormant.

| Key            | Type   | Required | Notes                                                    |
| -------------- | ------ | -------- | -------------------------------------------------------- |
| `url`          | string | yes      | Gotify server URL.                                       |
| `client_token` | string | yes      | Token for the receive stream and the application lookup. |

Both are mandatory once the section is present; neither has a default.

## `[systemone]`

Optional. Absent or `enabled = false` leaves the decision tools
(`systemone__ask_noul`, `systemone__ask_choice`, `systemone__ask_score`)
declared in every built-in-engine session's tool catalogue and refusing at
call time.

| Key          | Type    | Required | Notes                                                                                                    |
| ------------ | ------- | -------- | -------------------------------------------------------------------------------------------------------- |
| `enabled`    | boolean | no       | Defaults to `true`. `false` keeps the section (and the key) without enabling the tools.                 |
| `base_url`   | string  | yes      | The endpoint's base. forge appends `/v1/systemone`, or `/systemone` when the base already ends in `/v1`. |
| `api_key`    | string  | no       | Sent as a bearer token when set; omit it for keyless local hosts such as Ollama.                         |
| `model`      | string  | yes      | The model every call asks, e.g. `jev-latest`.                                                            |
| `timeout_ms` | integer | no       | Per-request timeout in milliseconds; defaults to 30000.                                                  |

`base_url` and `model` are mandatory once the section is enabled; a
missing one refuses the load naming the key - the message reads
``[systemone] `base_url` is required when `[systemone]` is enabled``
(or the same sentence for `model`) - and `timeout_ms = 0` refuses with
``[systemone] `timeout_ms` must be greater than zero``. A key the
endpoint itself rejects surfaces as a tool error naming `api_key`;
forge never substitutes another credential.

What the endpoint takes: up to 255 options in a choice question, 2 to 10
levels in a score question, and a whole request - state, instructions and
the question together - inside the live context, which OpenRouter lists
as 32000 tokens for these models. Upstream describes the shape as 32k of
state under a 64k request; the live 32000 is what to size against, with
the state kept well inside it. It serves about 100K tokens/s at 80
requests/s and bills $0.042 per million input tokens, rates upstream
notes can change without notice; the default 30s `timeout_ms` has ample
headroom.

## `[vault]`

Optional. Absent leaves the vault family - the thirteen single tools
(`vault__search`, `vault__get`, `vault__create`, `vault__update`,
`vault__trash`, `vault__restore`, `vault__fill`, `vault__attachment_get`,
`vault__attachment_put` and the four `vault__folder_*` tools) plus
`vault__batch` - declared in every built-in-engine session's tool catalogue
and refusing at call time. A session captures its vault facade when it
spawns, so adding the section lifts the refusal only for a new spawn; a
session already running without it keeps the not-configured refusal.

| Key            | Type    | Required | Notes                                                           |
| -------------- | ------- | -------- | --------------------------------------------------------------- |
| `url`          | string  | yes      | The Vaultwarden base URL, e.g. `https://vault.example.com`.     |
| `email`        | string  | yes      | The account's email; it is the salt the master key derives with. |
| `idle_minutes` | integer | no       | Minutes without a vault call after which the session locks. Omitted means no idle lock. |

The two account keys are mandatory once the section is present. A missing one
refuses the load naming the key: ``[vault] `url` is required when `[vault]` is
present`` (or the same sentence for `email`). Setting the section from a
session means sending both keys in one `settings__set` call: a single-key
write leaves a half section the loader refuses, and that refusal comes back
before the reader is asked to approve anything. An unknown key in the table
refuses the load like every other section, and `url` must be an `https://`
URL: an `http://` one refuses the load with ``[vault] `url` must be an
https:// URL; http is refused``. There is no built-in default, because
`forge.toml` is the one source of truth for the account.

`idle_minutes` is optional and omitted means no idle lock, which is what forge
did before the key existed. A number of minutes locks the shared session on
the first vault read after that much time without one, and the next vault call
asks for the master password or a device gesture again; `0` refuses the load
with ``[vault] `idle_minutes` must be at least 1; omit it for no idle lock``,
because a zero bound would lock instantly and no one means that. The home
read's `vault` field carries the session's `locked` state.

One session serves every agent and every session. It holds the derived keys
in memory only, zeroized, and never stores the master password: the first
vault call after a forge start parks a card whose masked field carries the
password over the local answer channel, and one unlock serves every card
parked behind it. A call the server rejects with 401 tries the refresh token,
and only a failed refresh locks the session and makes the next held call ask
again; `idle_minutes` adds the unused-session lock above. A reload that
changes this section rebuilds the session, which locks it; a reload that
leaves the section alone keeps it unlocked.

Every vault operation requires one approval, except that a batch `get` whose
reveal destination moved under its card takes one additional confirmation
card and a partly cached single `vault__get` whose cached fields lose their
approval while its card waits re-parks a fresh full-field card and takes that
approval; a declined or sent-back call is refused rather than approved. A
read the seat already had approved, repeated identically while the shared
session stays unlocked, reuses that approval and runs live against
Vaultwarden with no card, no `vault_ask_pending` frame and no pending bump
(the seat's `pending_request_seq` counter rises for every parked ask; a cached
read adds no pending entry and does not move it); its audit line records the
decision `cached`. Five read tools cache,
across six key kinds: `vault__search` per normalized query (trimmed and
lowercased), effective limit (default 20, clamped 1 to 100) and `detail` flag;
`vault__folder_list` one key per seat; `vault__get` metadata; `vault__get`
each revealed field as its own key; `vault__fill` per item, field and a tab
origin among the item's URI origins (a mismatch fill is never cached); and
`vault__attachment_get` per item, attachment and destination.
The attachment destination key is the
caller's spelling together with the resolved destination path the card draws
(the card shows the resolved path, with ` (given as <spelling>)` appended when
the spelling differs: two spellings of the same path are distinct keys, and a
changed resolved path re-approves). Approving a `vault__get`
with `fields` records the metadata approval beside each requested field, so a
metadata-only read of that item afterwards is cardless. Writes are never
cached; every valid write call parks a card.

An unlocked fill whose tab origin is not among the item's URI origins (or
whose item has no URI) parks the card with the origin mismatch called out:
the summary reads `type <field> for <item> into <tab> - origin mismatch:
the item's URI is X; approving also adds <tab> to the item's URIs` (`the
item's URIs are X, Y` for several, `the item has no URI` for none; a
non-login item, which cannot store a URI, omits the approving clause), where
`<item>` is the item's quoted name or `item <id>`, `<field>` is the field
name, `<tab>` is the tab's origin, and X and Y are the item's distinct URI
origins (scheme, host and port). A matched fill returns `{filled, field}`.
Approving types the value and, for a login item, appends the tab origin to
the item's URIs so a later fill on that origin is a matched fill (the primary
URI stays; a login with no URI at all gains the origin as its primary),
answering `{filled: true, field, remembered_origin}`; an origin already
listed skips the write and still answers it, and a non-login item (a card or
note, or a login that stopped being one before the run) adds no URI and
answers `{filled, field}`.
The remember write runs before the typing: a failed key check before the
write or a failed write returns the write error (`the operation did not
run: ...`, or `the server answered but the reply could not be read; check
before retrying: ...` when the write's success reply could not be read) and
types nothing; a typing failure after the write names the origin added and
the typing failure (`was added to the item's URIs`, or `was already among
the item's URIs` when the origin was already listed and the write was
skipped), and the value typed is read from the item as the remember step
left it (when that read fails the call types nothing and returns `the
origin <tab> was added to the item's URIs, but the value could not be read:
...` if the write added it, or the plain read error otherwise; a decrypt
failure there locks the session). A mismatch fill is never cached.
`vault__update` rewrites the primary URI and the URI-list entry that held
it, so a remembered origin that became the item's primary is replaced by
`vault__update patch.uri`; an origin appended beside an existing primary is
removed in the Vaultwarden web interface. A carded fill whose tab moved
away from the origin the card named refuses without typing and remembers
nothing: `the tab's origin changed; nothing was typed` on a mismatch card or
when the tab moved to another of the item's origins, while a matched or
locked card's move to an origin outside the item's URIs keeps the mismatch
answer (`the tab is on X but the item's URI is Y; nothing was typed`, or the
no-URI refusal). A locked fill parks its key-free card (`type <field> for
item <id> into <tab>`, no callout) and defers the origin check until
unlock: a mismatch after unlock refuses with `the tab is on X but the item's
URI is Y; nothing was typed` (or `the tab is on X but the item's URIs are Y,
Z; nothing was typed`, or `the item has no URI, so there is nothing to check
the tab against` when the item's key is held), types nothing, appends
nothing, leaves the session unlocked and re-parks no card; a later
vault__fill call on an origin outside the item's URIs parks the mismatch
card (or the no-URI card for an item with no URI). An unlocked fill on an
item whose organization key the session does not hold refuses before any
card: with a URI it answers `the item's URI could not be read, so there is
nothing to check the tab against`, and with no URI it answers with the
vault's missing-key error; a URI that fails to decrypt (a corrupt value or a
rotated key) refuses before any card with the crypto error and locks the
session. On a locked session the key-free card parks first and the item
fails at run after unlock with the vault's missing-key error when the item's
organization key is missing (with or without a URI), or with the crypto
error and locks the session when a URI fails to decrypt, typing and
remembering nothing.

The cache never serves stale data: every hit is validated against the live
fetch the call already makes. Item reads compare the item's `revisionDate`
and deleted state; search and folder list compare a vault fingerprint or a
folder fingerprint - the vault fingerprint covers every cipher's id,
revisionDate, deleted flag and folderId plus every folder's id and name, and
the folder fingerprint covers folder ids and names only, so an item write does
not re-park a folder list. On a mismatch the normal card is rebuilt from live
data, including edits made in the Vaultwarden web UI: an item mismatch drops
that item's entries for every seat across every kind, a search mismatch drops
every seat's search entries, and a folder-list mismatch drops folder-list
entries, while any still-current entry whose fact matches the live state and
generation is preserved. Here the validation fact is the live state an entry
must still match - an item's `revisionDate` and deleted state, or the search
or folder fingerprint - and the generation is the lock generation, which
advances on every lock. A lock or a seat release also stops a card whose wait
straddled it from caching its read afterwards; a write's clear removes the
affected cached approvals, and a later call revalidates against live data.
A `[vault]` reload that rebuilds the session clears the cache (an unrelated
reload keeps the session and its cache). A write clears what it could affect just before its
server send: an item write clears that item's entries across every seat and
all searches, a create clears searches, and a folder write clears searches
and folder lists. The whole cache is cleared when the vault locks - by
command, idle timeout, failed refresh or key rotation - when a `[vault]`
reload rebuilds the session, and when forge restarts. A despawn, a close, a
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
worktree (the worktree-obstacle refusal). A cascade
close - closing a project's orchestrator - clears the orchestrator seat's
approvals and the approvals of every thread-row seat in that project, live or
stranded (a thread row with no live session). A fresh spawn (a new occupant
rather than a resume) for the same label after a crash clears the seat's
entries as it starts, before the new occupant can be seen on the seat, so even
a crashed occupant that still owns the slot cannot pass its approvals on.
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
clears nothing),
so a stale death cannot clear a live successor's own cached approvals; what
stops a replacement occupant inheriting them is the fresh-spawn registration
clear above. A cached read whose approval becomes
invalid while
it is running - the vault locks, the seat is cleared, or a write clears the
item or search - aborts without typing, writing or returning decrypted
content, audited `cached` with a `failed:` result.

A partly cached single `vault__get` with `fields` parks only the uncached
fields, and its card names only those; the result and the audit `field` list
still carry every requested field. A `vault__get` row in a batch keeps its
full requested field list on the card, since approval covers every field of
the row. If the session locks while that partial card waits, or a write to the
item or a changed revision or deleted state invalidates its cached fields, the
gate discards the answer and re-parks a fresh full-field card against a fresh
reveal destination, whether the session is still locked or an unlock opened it
again in the meantime; the discard appends an audit line (`approve` with a
`failed:` result saying it re-parks a full reveal card) beside the fresh
card's own line. A single `vault__get` whose requested fields had none already
approved and whose reveal root a lock cleared while the card waited is still
not re-prepared: it fails with `the vault locked while the card waited;
nothing was written`.

`vault__search` takes an optional `detail` boolean (default false).
`detail: true` adds the `vault__get` metadata keys to each hit beside the
default seven keys (`id`, `name`, `username`, `uris`, `folder`, `collection`,
`updated_at`): `type`, `folder_id`, `collection_ids`, `favorite`,
`revision_date`, `deleted_date`, `attachments`, `card_brand`, `totp`, `factor`
and `custom_fields` (field names only, never a secret value); the search card
and its summary are unchanged, and `detail` is part of the cache key.

`vault__batch` submits up to 50 of those single tools in one call under
one approval card (or with no card when every action is an already-cached
read, which runs directly and audits its rows `cached`): an ordered `actions` list of `{tool, args}` entries, where
`args` is exactly the object that tool takes. The secret file keys
(`password_file`, `notes_file`, `totp_file`, `number_file`, `code_file`,
`custom_fields_files`) and the `generate` flag (a boolean that mints the
password in process) sit inside each action's `args`, not at the batch top
level. Every action is validated and prepared before any
card parks: its arguments are parsed against its own tool's closed schema,
its secret file routes and attachment upload file are resolved and read, its
reveal destination is resolved, and the create type-field check, reveal field
validation and attachment checks run (a patch's item-type check runs only when
the action runs, after approval). The first invalid action refuses the whole
batch at prepare, naming its position and tool, with nothing parked and
nothing audited. The attachment files an
`attachment_put` action reads count against the single attachment cap across
the batch: the total prepared bytes may not exceed 525 MiB
(`MAX_ATTACHMENT_BYTES`), and the action that crosses it refuses the whole
batch at prepare, naming its position and tool.

Preparation needs the vault's keys only for item lookups, the fill origin
match and the names the card draws (an open-session card draws the item name
and id; a locked card shows the id in place of the decrypted name for an
existing item or folder, its summary naming the id, while a create or
folder-create card draws the caller-supplied name, a folder-update card the
folder id and the new name, and a search card its query, since none of those
needs decrypted metadata; the field, destination, masked diff and fill origin
are still drawn). The decrypted name appears after unlock in the audit line
and in the operation's own result where the tool returns one (get, update,
trash, restore, search, folder_list and folder_delete carry names; fill
returns `{filled, field}` (a locked fill never remembers; the `{filled,
field, remembered_origin}` shape belongs to the unlocked login mismatch
fill), attachment_get `{path, size, sha256}` and attachment_put the
attachment file's own name only, so none of those three carries the item
name). While the shared session is locked those checks are deferred: the
batch parks with what can be known without keys (the fill action still reads
the tab's origin), the unlock refills the decrypted item names: the result
rows' `summary` carries the refilled summary and each action's `result` is
that tool's own payload (carrying the name only where the tool returns one),
and the audit JSONL lines record `item_name` (their fields are `at`,
`caller`, `tool`, `item_id`, `item_name`, `field`, `decision` and `result`,
with `query` added on a search line, so a non-search line keeps exactly those
eight base keys; `decision` is `approve`, `cached`, `decline` or `send_back`,
and `result` is `ok` (`ok: remembered <origin>` when an unlocked fill
appended the origin to the item's URIs), `not run` or a failure string, never
a summary); a batch card restamped by another call's unlock keeps its
as-parked rows; and a deferred check that fails at run fails only that item
while the rest still run and remembers nothing.

The batch card lists every action in the agent's order, with the count line
- `N vault actions, applied in order`, or `1 vault action, applied in order`
for one action - as its headline. A batch whose every action is an
already-cached read by the same seat while the session stays unlocked runs
directly with no card and audits every row `cached`; any other batch
parks the card. An unlocked fill row whose tab origin is outside the item's
URIs (or an item with no URI) still parks the batch card, with that row's
summary carrying the origin mismatch callout and, for a login item, `;
approving also adds <tab> to the item's URIs`; approving runs the fill and
appends the tab origin to the item's URIs like the single tool (the row's
result adds `remembered_origin`, whether the fill wrote the origin or found
it already listed; a non-login item adds no URI and answers `{filled,
field}`), and a mismatch fill is never cached. When approved, the batch runs
the actions in that order, one after another, caches each read action that
ran and succeeded under the lock generation captured at its prepare (a card
whose wait crossed a lock runs its reads but seeds nothing) and never a
write, and audits every row `approve`; a decline or send-back runs nothing
and audits every row `decline` or `send_back` with result `not run`. If an
action fails the rest still run, and the tool result
is `{results: [{index, tool, summary, outcome, result|error}]}` in that
order: `index` is the 1-based position (an integer), `tool` the action's
wire name, `summary` the row's summary, `outcome` `applied` or `failed`, and
either `result` (the named single tool's own JSON result) or `error` (a
string). `is_error` is true when any action failed while the JSON body
stays. Most failed write actions' `error` carries the operation's outcome
class in prose - "the operation did not run: ..." when nothing ran, "the
server answered but the reply could not be read; check before retrying: ..."
when a success status came back with an unreadable reply; a write that landed
or partly landed returns a plain message naming what landed (a create
returning 2xx with no id, an attachment upload failing after its slot exists),
a transport error sending a write before any step landed is wrapped "the
operation did not run"; a transport error reading the write's own success reply
is the unreadable-reply class; a transport error after a landed step keeps the
plain landed message. A read the tool makes before its write keeps its own
error text when the reply is unreadable; the exception is the fresh server
sync a write runs just before sending to confirm the account's wrapped user
key has not changed, whose failure is wrapped "the operation did not run".
A failed read or a refused fill returns the operation's plain error text. The
class is in the prose, not a JSON key. A declined or sent-back batch returns a
plain refusal error, not a `results` list.

A locked batch card's approval unlocks the shared session and runs the
actions in order, with no second card. **A destination confirmation is the
one additional approval card on a path where the first approval otherwise
runs the batch**: the trigger is any lock or cleared reveal root that makes
the vault ask gate re-prepare a batch `get`'s stale reveal directory
(including a lock during or after the post-unlock refill), not only a lock
during the batch card's wait. When that happens, the vault ask gate parks a
second `vault_batch_ask_pending` card under a fresh `id` whose headline
`summary` is `the reveal destination moved; approving runs the batch at the
new destination`; the blocked call waits for `respond_vault_ask { key, id,
answer }` addressed to that new `id` (not the original batch id). Its rows
carry the refreshed destinations, names and summaries; the card parks on an
unlocked session. Nothing has run before this
card: the `get` runs only after that card is approved, and when no
destination changed there is no second card. A decline or send-back at the
confirmation card runs nothing (the whole batch is audited `not run`). A
retry card from it re-parks from the as-parked rows with the confirmed
destinations, never the names or summaries the unlock refilled. A lock that
leaves the session locked before the confirmation card can park fails the
batch with the `Locked` error (`the vault session is locked; the next call
asks for the master password`) before any action runs and parks no
confirmation card. A lock during the confirmation card's wait that clears
the root re-parks a failure card naming the lock (`the vault locked while
the card waited; unlock it again to retry`) when the confirmation's approval
carries no unlock material, and fails the batch with `the reveal destination
moved again; nothing ran` when the card's own unlock opens the session but
the refreshed destination moved again, the audit recording the same. The
locked card's rows carry only what needs no keys (an existing item or folder
draws the id in place of the decrypted name; create and folder-create draw
the caller-supplied name, folder-update the folder id and new name, a search
row its query, and a folder-list row no item; each fill action still reads
the tab's origin); after the unlock the refill supplies the decrypted item
names - the result rows' `summary` carries the refilled summary and the
audit JSONL lines record `item_name` (a fill row's summary also carries the
item's URI origins as `(the item's URI is X)` for one distinct origin or
`(the item's URIs are X, Y)` for several; an item with no URI fails with
`the item has no URI, so there is nothing to check the tab against`; a fill
whose tab moved to another of the item's origins than the origin its card
named fails with `the tab's origin changed; nothing was typed`, while a tab
on an origin outside the item's URIs answers `the tab is on X but the item's
URI is Y; nothing was typed` (or the URIs form); actions with no decryptable
item stay as they were), while the headline stays the count line. A refused
unlock that a retype fixes re-parks a failure card whose headline is the
refusal sentence:
`the master password was refused; type it again to retry` (`LoginRefused`),
`the vault locked while the card waited; unlock it again to retry` (`Locked`),
or `the device unlock was refused; enter the master password to retry`
(`ReleaseRefused`); the `Locked` refusal class is the lock overtaking the
unlock's own network work, distinct from the terminal `Locked` error (`the
vault session is locked; the next call asks for the master password`); the
retry card re-parks from the rows as they were parked (a card parked on an
open session keeps its rows' item names and summaries, while its headline
summary becomes the refusal sentence; a card parked while locked stays
key-free), and its retry unlock runs the batch without a further
approval card. Any other unlock failure (prelogin, sync, key or transport)
ends the batch with the tool row's error and parks no retry card. If the
session locks while the card waits, the card draws the unlock fields: an
approval carrying unlock material offered on the card itself (a typed master
password or the device gesture) opens the session in place and the
already-approved batch runs; an approval carrying no unlock material on a
card parked locked answers with the `Locked` error (`the vault session is
locked; the next call asks for the master password`) and runs nothing, while
a card drawn unlocked that locked while it waited re-parks the failure card
naming the lock (`the vault locked while the card waited; unlock it again to
retry`), whose retry unlock runs the batch. A second relock after that retry
fails the batch with the same `Locked` error. A `[vault]` reload during or
after the unlock fails the batch with `the vault configuration changed while
the call was parked; nothing ran` (the `SESSION_CHANGED` error) and runs
nothing. A card
id is spent as its answer lands, so a late or duplicate answer is refused.

A `vault__get` action with `fields` in a batch lands in its own private
subdirectory under the session's reveal root, so two gets in one batch keep
both sets of files; the next reveal (single or batch) or a vault lock clears
the previous plaintext, and a clean process exit removes the temp directory
(a killed process leaves it under the temp root until the OS clears it). Any
lock or cleared reveal root that makes the vault ask gate re-prepare a batch
`get`'s stale reveal directory (including a lock during or after the
post-unlock refill)
parks the destination confirmation card above; when no destination changed
there is no second card.

Every vault operation requires one approval (a batch `get` whose reveal
destination moved under its card takes one additional confirmation card, and
a partly cached single `vault__get` whose cached fields lose their approval
while its card waits re-parks a fresh full-field card and takes that approval;
a declined or sent-back call is refused rather than approved) and appends one
line to `<app-support>/vault/audit-<config-dir-store-key>.jsonl` - when, who,
which tool, which item and field, the decision and the outcome, never a
value. The fields are `at`, `caller`, `tool`, `item_id`, `item_name`,
`field`, `decision` and `result`; a search line adds `query`, so a non-search
line keeps exactly those eight base keys. The decision is `approve`, `cached`,
`decline` or `send_back` (a cardless run records `cached`), and the result is
`ok` (`ok: remembered <origin>` when a fill appended the origin to the item's
URIs), `not run` or a failure string. A prepare-time fetch failure for a read
whose seat holds a cached candidate writes one `cached` line with a
`failed:<class>` result before the call errors, on a single call and a batch
action alike; an invalid or refused call without a candidate writes none.
Every action of a batch that is approved, declined, sent back or
fails after it is parked appends its own line on the same terms (a batch
refused at prepare writes none, apart from the prepare-time candidate fetch
failure above; one whose seat is torn down after prepare but
before its card is shown writes a failed line for each action; and one
abandoned by a seat teardown while its card is parked writes no per-action
line, as a single call does);
the lines carry no batch id or action index, so one batch's lines
are correlated by caller, time and tool. The approval that carries the unlock
also approves the operation, so it writes the per-action lines on the
operation's outcome, and the unlock itself still appends its own
`event: "unlock"` lifecycle line to the same file; a decline, a send-back or a
failure writes the per-action lines on the same terms. The file rotates at 10 MB
into `.1` through `.6`, so the six most
recent chunks and the current file are kept.

## `[[slack]]`

Optional, and repeatable: one entry per Slack workspace. Absent or empty
means the Slack connector stays dormant. Creating the Slack app and minting
the user token it needs is covered in [Slack setup](./slack-setup.md).

| Key                | Type    | Default | Notes                                                                                                                                                                                                                       |
| ------------------ | ------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `workspace`        | string  | none    | Label for this workspace, distinct per entry. An org or project binds to it with `workspace = "<label>"`; the Slack tools then act in it with no argument from the caller.                                                    |
| `token`            | string  | none    | User token, `xoxp-...`.                                                                                                                                                                                                     |
| `app_token`        | string  | none    | App-level token, `xapp-...`, that opens this workspace's Socket Mode connection. With it, events arrive as they happen; without it the workspace is polling-only. It acts for the Slack app rather than the user, so it can read nothing: every read still uses `token`. Changing it takes effect after a forge restart. |
| `poll_seconds`     | integer | `5`     | Sweep interval for this workspace's conversations, in seconds. Values below 5 are raised to 5 - the floor is a conservative margin, not an exact boundary: each pass's slice is the share scaled to the interval, rounded down and clamped to at least one call, and that arithmetic is what holds the rate inside the tier - and 0 is refused at load. Followed-thread replies ride the replies share on their own cycle - about twenty minutes at the measured 725-thread set, about thirty when a busy batch leaves the walk its floor - so a faster clock does not shorten that cycle. |
| `dm_poll_seconds`  | integer | `150`   | Sweep interval for the DM class, in seconds. It covers every DM in the workspace rather than a list and runs on its own slower clock; each pass reads only within its share of the call allowance and resumes where it stopped, so a large inbox cycles across passes rather than costing one history call per DM per pass. Values below 10 are raised to 10, and 0 is refused at load: "slack workspace '&lt;label&gt;' sets dm_poll_seconds = 0; the fastest DM sweep is 10 s". |
| `thread_idle_days` | integer | `14`    | Drop a followed thread with nothing new for this many days. A thread the user is in gets four times this window - a longer bound, not an exemption - and a thread that quiet is resolved in practice, whatever its parent's age. |
| `stale_after_hours` | integer | `24`    | Mark a delivered block's header with its newest message's age once that message is at or past this age. Zero turns the mark off; nothing is dropped.                                                                        |

`workspace` and `token` are mandatory once an entry is present. Four
mistakes fail the load rather than booting a connector that cannot work:
an empty `workspace`, an empty `token`, an `app_token` set to an empty
string - "slack workspace '&lt;label&gt;' has an empty app_token; remove the
key for a polling-only workspace" - and two entries sharing a `workspace`
label. An unknown key inside an entry is rejected, so a near-miss fails
loudly.

A workspace becomes a project's workspace only when a scope binds it:

```toml
[[orgs]]
name = "Work"
accounts = ["Work"]

  # Every project in the org acts in this workspace.
  [orgs.slack]
  workspace = "Work Slack"

  [[orgs.projects]]
  name = "service"
  path = "~/Projects/service"

  # This project acts in a different one.
  [orgs.projects.slack]
  workspace = "Service Alerts"
```

Each `[orgs.projects.slack]` block attaches to the MOST RECENT
`[[orgs.projects]]` header, like every other nested table there. A
project's binding wins over its org's; a project with neither leaves the
Slack tools refusing with the key to add, not asking for an argument.

A binding that names no `[[slack]]` label fails the load, naming the
label it asked for and the ones that exist:

```
forge.toml at <path> is otherwise invalid: [[orgs]] slack: no [[slack]] workspace named 'acme'; configured: Service Alerts, Work Slack
forge.toml at <path> is otherwise invalid: [[orgs.projects]] slack: no [[slack]] workspace named 'acme'; configured: Service Alerts, Work Slack
```

A session whose project binds nothing (and whose org binds nothing)
answers every Slack tool with the keys to add:

```
no Slack workspace is bound to Work/service; add [orgs.slack] workspace = "<label>" to the org, or [orgs.projects.slack] workspace = "<label>" to the project in forge.toml
```

A binding to a `[[slack]]` entry added since the last start has no token
loaded yet, and names the way out instead of pretending the key is
missing:

```
the [[slack]] workspace 'Work Slack' is bound but not live; a [[slack]] entry added or renamed since boot needs a forge restart
```

There is no default binding: a project that names nothing is left
unbound rather than picking up the only configured workspace, because
two orgs may share one Slack install and an implicit choice would post
as the wrong one.

A binding governs the tools, not delivery: a stored subscription keeps
delivering into the project that created it, whatever the project later
binds, because the record is the explicit statement of where those
messages go. So removing a binding stops a project acting in that
workspace without silencing what it already watches, and rebinding a
project leaves the previous workspace's subscriptions delivering:
`slack__list` shows only the newly bound workspace's records, while the
old ones stay listed in the Inspector's Slack section for the project,
where their ids are the handle `slack__unsubscribe` takes.

The token is a credential, so it lives here rather than in the state
store beside the subscriptions. forge proves it with `auth.test` at boot
and logs the team and user it resolves to, or the failure; a workspace
whose token fails keeps its conversation sweeps running but its mention
stream stays down - the sweeps cannot recognise `<@U...>` without it -
and forge retries the proof in the background until it succeeds.

## The task board's chase

**Fixed behaviour, not configuration.** There is no `[tasks]` section:
`forge.toml` refuses one - and any key like `stale_hours` - as an unknown
key, and the chase has no switch: the sweep runs every 30 seconds,
always. What it asks, and on what clock, is a constant in the code:

- **The no-movement window is 4 hours.** A row with no update for that
  long draws the `no movement` mark; a ready row with no owner and a
  resource wait ask the orchestrator every 30 minutes once they pass it,
  and a dependency wait is chased per blocker as below. The estimate is
  what arms the chase for a row that has one;
  this is the fallback for rows that have none. **A wait parked by design
  carries neither mark and draws no stall ask**; un-parking restores both
  from its age again. **A dependency wait's `on` is a blocker set**: a row
  waits until the last blocker in it ends or is removed - ending or
  deleting one blocker of several shrinks the set and keeps the wait, and
  the last one releases the row: the wait is cleared and the row returns
  to pending (not the pick's `release` action, which takes back
  `reserve for you`). **A dependency wait whose
  chain through any blocker ends on a wait on the user asks nobody for
  that blocker, however many links deep**: the blocker is a question only
  the person can answer, so neither the dependency ask nor the drive names
  the dependency row for it; the user wait it ends on is the drive's to
  name on its own account - an unparked, unsnoozed user wait is named
  inside its period, any user ask is named once its period passes
  (parked or not, snoozed included), an unparked, unsnoozed look is named
  whether or not its period has passed; a parked look is never named, and a
  snoozed look is not named while its snooze holds.
  The chase
  asks each chaseable blocker's owner - once the row is overdue (its wait
  past the 4-hour window and unparked, or a finite row past its estimate),
  one message per non-terminal blocker whose own
  chain ends on neither the user nor the orchestrator, falling back to the
  orchestrator when the blocker has no live owner - so each blocker of a
  multi-blocker wait is chased on its own 30-minute clock.
- **An orchestrator wait asks the orchestrator directly, or hands the cut over.** A row waiting on the project
  orchestrator's own answer carries the question; a questionless one is the hand-over
  shape, custody of the cut held to its merge or close, chased to land the cut, or say
  why it has to stay open. A stopped orchestrator hears it from the
  drive with no age window on the wait itself - the drive caps how often a
  changed claim speaks, not how old a wait must be - and once the wait is
  past the window the chase tells the orchestrator every 30 minutes to answer it
  (or, for a hand-over wait, land the cut) or say why it has to stay open. A dependency chain through a blocker that ends on an orchestrator
  wait asks the blocker's owner nothing for that blocker, for the same reason a
  chain that ends on the user asks nobody: only the orchestrator can end it.
- **The drive names a live thread whose turn ended with a Pending or
  InProgress row it owns not moving.** Past ten minutes untouched, and a
  stopped project's orchestrator is told which thread is idle on which row, once
  per claim. A thread that is working (a turn in flight, a prompt queued for the CLI, or
  background work the CLI reported - subagents or background bash), and one
  whose rows all moved inside the window, are not named; a parked row is the wait facts' to carry, not a
  stall. That clock is the drive's, which runs while the orchestrator is stopped;
  the chase above is the 30-minute cadence.
- **A stopped, live orchestrator hears the waiting set.** The nudge names the user asks whose waiting period has passed - parked or not, snoozed included - and the unparked, unsnoozed rows waiting on the user inside their period (an unparked, unsnoozed look is named whether or not its period has passed; a parked look is never named, and a snoozed look is not named while its snooze holds), the unparked rows waiting on another row and on a resource, and the unparked rows blocked on the orchestrator's answer or on a row it owns, up to three subjects of each with the rest counted. Within each list a multi-blocker dependency row is named once, with every blocker that list carries; the count is of rows, not blocker pairs. It shows the holder - the thread that owns the row - for the user, dependency and resource rows, not for a row blocked on the orchestrator's answer. A parked user ask inside its waiting period and a snoozed user ask inside its period are quiet, and a dependency row whose chain through a blocker ends on a user wait is not named for that blocker (the user wait it ends on is named on its own account - an unparked, unsnoozed user wait inside its period, any user ask once its period passes (parked or not, snoozed included), an unparked, unsnoozed look whether or not its period has passed, never a parked look, and a snoozed look only once its snooze lapses). It also names an in-flight row with no live owner untouched past ten minutes: a Pending or InProgress row whose thread is failed or gone, or an in-progress row owned by nobody, and never a pick reserved for the user. The ask is that every one of them moves now - continued, handed to a thread, answered, advanced, re-surfaced with `tasks__raise`, asked directly, withdrawn, parked - and that any row which stays says why. A look the nudge names is shown and put to the user directly by its holder (the proof in the chat as screenshots or measured evidence - never a `documents__hand_off` reviewable card or a `browser_hand_off`; `AskUserQuestion`, approve or send back); a thread holding a look does so itself and messages the outcome to the orchestrator, which records the user's approve with `tasks__approve` or the send-back update and never re-asks a look a thread has put to the user; the orchestrator holding a look asks the user directly itself. Every unparked, unsnoozed waiting row is answered, advanced or re-surfaced, and every user ask past its waiting period (parked or not, snoozed or not) whose default is `escalate` or `reask`, or whose acknowledgement the drive names as forgotten, has its holding seat put the question to the user directly with `AskUserQuestion` and record the answer on the row - the holding thread on its own row with `tasks__answer`, messaging its orchestrator the outcome, while the orchestrator records nothing for an ask on a row a thread holds - never merely annotated; an `expire` default ends the row canceled; a hand-over wait is held only to its cut's merge or close. A live thread holding a user ask past its waiting period whose default initiates the direct ask, or whose acknowledgement the drive names as forgotten, is nudged directly, by a delivered turn, to put the question to the user directly with `AskUserQuestion`, record the answer on the row itself with `tasks__answer`, and message its orchestrator the outcome with `agents__send_message`; that nudge needs no live orchestrator session. A live thread holding an unparked, unsnoozed look is nudged to show the proof in the chat as screenshots or measured evidence (not a hand-off) and put the look to the user directly with `AskUserQuestion` (approve or send back) and message the outcome to its orchestrator once the orchestrator's session is running, while a live thread holding an unparked orchestrator answer wait is nudged to message its orchestrator once the orchestrator's session is running - a waiting state is never a resting state. A sleeping orchestrator is never woken: the drive names the set at its next start.
- **An in-progress row past its estimate asks its owner once** and is
  parked waiting on the owner; a restated estimate (a different duration)
  arms the nudge again once the row is back in progress; a wait that
  resolved asks its waiter once to resume it. A waiting or pending row is
  not being worked, so its worked time past an estimate draws no overrun
  nudge.
- **A row still past its estimate 30 minutes after its re-plan ask tells
  the orchestrator once per estimate**, whether it is still in progress or still
  waiting in the park the chase wrote. A row waiting on the user, on a
  dependency, or parked by its owner is never escalated. The escalation is
  authority: rescope, reassign, take over, or restate the expectation.
- **A failed row, one whose owner is gone, an epic still owing its retro,
  and one ready to close each tell the orchestrator every 30 minutes** while the
  state holds.
- **A thread holding no row is named when it drifts, again every 30
  minutes while it stays drifted**, and at once after it accounts and
  drifts again.
- **A user ask carries its waiting period as its `due`**: while the period runs a parked ask is exempt and an unparked, unsnoozed ask is re-surfaced at each board sweep - when the orchestrator's session starts, when the drive nudges it, and on demand - with `tasks__raise` while it remains open and unanswered; a snooze is a pause, and the ask returns when it lapses. Once the waiting period has passed (its `due` has passed) and the ask is still unanswered - parked or unparked, snoozed or not - its default runs: escalate tells the orchestrator the ask went unanswered and the direct ask is owed (the seat holding the row puts the question to the user directly with `AskUserQuestion` and records the answer on the row; a holding thread asks directly, records the answer on the row itself with `tasks__answer`, and messages its orchestrator the outcome with `agents__send_message`, while the orchestrator records nothing for an ask on a row a thread holds); reask re-notifies the orchestrator, re-arms the deadline and owes the direct ask the same way; expire ends the row canceled with the reason kept. When the drive names an acknowledgement as forgotten, the direct ask is owed the same way. When the asker names none, the row is minted with escalate one day out; a parked ask keeps the `due` it holds, a fresh deferral is stated with `parked: false` and the new `due`/`default` before the park, and a user ask carrying no `due` is given one at the sweep (a parked one by that two-write path). An ask on the user carries its recommendation in one word in `detail` when a recommendation exists; a look carries none. A parked user ask stays exempt only until its `due` passes, never past it; a parked look stays exempt past its due and never runs a default; an unparked look's due default still runs (`escalate`/`reask` send the orchestrator a message and spend or re-arm the deadline; `expire` cancels the row) but the look never becomes a due-initiated direct ask and keeps its own approve/send-back path; a snoozed look is not named in the drive's nudge and no thread is nudged for it while its snooze holds. A wait revived without a stated due keeps an unspent deadline and drops a spent one. A snooze quiets the wait, ask or look, and leaves its deadline running. A look keeps its own gate: the seat holding a look shows the proof in the chat as screenshots or measured evidence - never a `documents__hand_off` reviewable card or a `browser_hand_off` - and puts the look to the user directly with `AskUserQuestion` (approve or send back) - a thread holding a look does so itself in its own chat, then messages the outcome to its orchestrator, which records the user's approve, quoted, with `tasks__approve` (a send-back: the row's existing detail with the user's words composed onto it, re-sent whole (`tasks__get` first) as the row moves back to in_progress with `tasks__update`, then the owner told to resume with `agents__send_message`); the orchestrator holding a look shows the proof and asks the user directly itself. The orchestrator never re-asks a question a thread is putting or has put to the user.

## `[server]`

The socket: one WebSocket served from the process that already owns the
sessions, so a client costs a listener rather than a second scheduler.
On by default, so a restart leaves it serving. The section also carries the
startup gate the boot runs before any listener binds.

| Key       | Type       | Default     | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| --------- | ---------- | ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `enabled` | boolean    | `true`      | Whether the server starts with forge. `false` is the opt-out, and the boot is identical either way - the socket simply does not bind.                                                                                                                                                                                                                                                                                                                                        |
| `port`    | integer    | `8790`      | The port the server binds on `bind`, and a client is pointed at it by hand. `0` fails the load outright (`ServerPortInvalid`), and so does the gateway's own port (`ServerPortTakenByGateway`) - two listeners cannot share one. Neither check runs while the socket is disabled: a stale port on a section that never binds cannot stop the boot.                                                                                        |
| `bind`    | IP address | `127.0.0.1` | The interface the server listens on. Loopback by default: reaching it from another machine means naming that machine's interface here, usually the WireGuard address. **forge is reached over loopback or a private network and is never exposed publicly.** That is the whole reason the socket carries no authentication - the private network is what the access control stands on, not a proxy to be added in front of a public bind. |
| `startup_gate` | string (path) | unset | An executable forge runs as a child at startup and waits on, before any listener binds. The value is an absolute path to a script, not a shell command line: forge executes it directly, so it takes no arguments, gets no shell expansion (no `~`), and needs a shebang and the executable bit. The operator supplies that script; forge only runs it. A value that is empty or not absolute fails the load (`ServerStartupGateNotAbsolute`), whatever `enabled` says, because the gate runs whether or not the socket binds. A non-zero exit fails the boot and forge exits non-zero, which is what a supervisor's KeepAlive retries. **A configured path is never skipped**: one that is missing, not executable, or otherwise unspawnable fails the boot the same way, and only an absent key means no gate. There is no timeout, because the gate may wait minutes on the machine's own infrastructure; the boot waits as long as it takes. Its stdout and stderr are inherited from the server, so they land wherever the server's own output goes and appear as the gate writes them, and its stdin is `/dev/null`, so a gate that reads stdin sees EOF rather than waiting on a terminal. It runs once, on the boot path, and never again once serving has started; a reload of this key is named in the log as needing a restart. **Why it exists:** macOS attributes a file access to the process launchd spawned, so a daemon launched through `bash` makes every thread's Bash tool attribute to bash and a Full Disk Access grant on the forge binary never applies. Running forge directly as the daemon's program fixes that, and this key is what lets the machine's own infra gate still run first. |
| `allowed_origins` | array of strings | `[]` | Browser origins allowed to open the socket, beside the shell's own, the server's own address (`http://<bind>:<port>`, with the loopback aliases), and any page served on the user's own machine - the `localhost` name or any loopback IP address, on either web scheme and any port, in every build (a dev client is the case). A web client served from another address has its page origin listed here; any other origin is refused at the upgrade before the greeting, and a request that sends no `Origin` at all is a native client and is allowed. The authority is read as a host and an optional numeric port, so a lookalike such as `localhost.evil.com` or `[::1].evil.com` stays refused. Live: the next upgrade reads the new list. |
| `first_frame_cap_kb` | integer | `512` | How many kilobytes of conversation a session's first snapshot carries. The newest turns are kept while they fit and the rest is paged through `more`, so a switch paints the page it is handed at once and the rest is available through `more` as the reader or the column asks; no turn is dropped and the order does not move. **A turn that alone is over the budget is served in pages of its own**: the page carries the turn's newest rows that fit and the cursor names the row above them, so the reader's fold is bounded and the history above stays reachable through `more`. The bytes counted are the bytes served - a turn's repeated progress frames are pruned to their latest copy (thinking-token counters, summed into one frame per dispatch; a call's `tool_progress` heartbeats; a hook run's progress; a sub-agent task's progress), and one handshake, status line, background-task list, command list and VCS state is carried per page rather than one per turn. Every lifecycle frame and a workflow's `task_progress` tick are served every time, because the live path draws a row for each. Every turn and every row the pages serve is reachable and a page is never empty. The page also stops at twenty turns (or pieces) whatever the budget. `0` turns off the byte cut - no turn is split - not the pruning, so the twenty turns arrive whole with their repeated progress frames still served once; a value that is not a whole number fails the load, naming the line and the key with the value redacted. Over loopback the socket write and the client's fold measure about 1 ms and 2 ms per megabyte, so this key is about the network: measured through a rate-limited socket, a 5.5 MB first page reaches the client in about 0.66 s on 100 Mbit/s and 2.7 s on 20, against 0.16 s and 0.6 s once the 512 KB budget has cut it to 1.16 MB. |
| `more_page_cap_kb` | integer | `512` | How many kilobytes of conversation one `more` page carries, and the budget that also bounds a pushed `settled_turns` turn-end delta. The first snapshot has had a byte budget since `first_frame_cap_kb`; a `more` answer was cut by its turn count alone, so one large turn crossed whole and a single page could be tens of megabytes. The newest turns are kept while they fit, **a turn that alone is over the budget is served in pages of its own** - its newest rows that fit, then the rest of it on the page above - and the page's cursor names the row above it as it always did: no turn is dropped, and the walk reaches every turn and every row the pages serve. The bytes counted are the bytes served, after the per-turn and per-page pruning `first_frame_cap_kb` describes. A page the budget cuts is logged at DEBUG as `page_cut_by_budget`, naming the seat, the key the budget came from (`more_page_cap_kb` or `first_frame_cap_kb`), the budget, the pieces kept and the turns available. A `settled_turns` delta (the rows added since the previous turn end) over the budget carries only its newest piece(s) under the budget, with no cursor: older rows remain only if the client already holds them (from live frames or a page carrying a cursor), until a reader page; a delta the budget cuts is logged at DEBUG as `settled_turns_cut_by_budget`, naming `slot` (the seat), `budget_key` (`more_page_cap_kb`), `budget` and `pieces_kept`. `0` serves the page the client asked for, or the delta all the rows added since the previous turn end, whole and unsplit, with the pruning still applied. **A dispatch page - the read an expanded agent row asks for - takes the same budget**: both the in-memory dispatch store (the sub-agent frames an expanded agent row reads on demand, kept per seat and per dispatch) and the on-disk sidecar (the sub-agent's own transcript beside the session transcript) are cut under that cap, and a page that serves frames carries at least one (an empty answer carries none); the dispatch's own frames ride ahead of the cut and count against the budget, outside the cursor arithmetic, and a call and its result stay on the same page by stepping back up to 8 frames past the budget to reach the call - a step-back that may exceed the budget - while a call further than 8 frames back leaves the result served alone. The sidecar read spends one aggregate 8 MiB byte budget across every selected sidecar body of the dispatch's tree; every selected body must be given its full first read window (its newest 1 MiB, or the whole body when smaller) up front, or the read refuses and the page answers `unavailable` rather than a partial tree. Growth of the loaded windows stops when the budget is spent: once every nested sidecar's rows are placed and every selected body with unread bytes holds a loaded row, a tree whose first windows fit but whose bodies exceed the budget serves pages cut under the page budget, each carrying a cursor, until the pagination reaches an unread window that cannot be loaded, where the page answers `unavailable`; a tree that cannot place a nested sidecar's rows while another selected body still holds unread bytes, or grow a body with no loaded row, within the budget answers `unavailable` before any page; a nested sidecar that no loaded row names is emitted after the root sidecars once every other selected body has reached its start and its own body has reached its start or holds a loaded row, its own unread rows remaining a frontier, and it stays there once every body is read. A selected sidecar body is one whose `.meta.json` `toolUseId` names the dispatch (a root sidecar), or a descendant of one through `parentAgentId` (a nested sidecar); a nested sidecar's rows are placed after the row naming its dispatch, in that row's tool-use order, and a body's read window doubles from 1 MiB up to a maximum of 64 MiB. |
| `tool_record_cap_kb` | integer | `64` | How large a frame's `tool_use_result` may be in anything a client is served, in kilobytes. **A record over it is reduced first**, keeping only the keys a client draws (a mutation's patch and outside-edit mark, a question's answers and notes, and a Bash call's edit diff); when those alone are still over, it keeps the one key the row's drawing needs - a question's `answers` or an edit's `structuredPatch` - so a question whose typed notes pushed it over keeps its answer and draws as the card it was. A Bash record whose edit diff alone is still over the cap becomes the `{"omitted": true, "bytes": N}` marker, keeping `userModified` when set; other records reach that marker only when nothing drawable fits. Every path to a client is bounded - a page, a `more`, the live stream, the pushed `settled_turns` turn-end delta and both repairs - while the transcript keeps the record whole and the tool-result block draws as always. Every record a served copy bounds is logged at DEBUG as `tool_record_capped`, naming the seat, the tool call, the record's original size, the keys it kept and its `disposition` (`reduced` or `omitted`), so a reader asking where a payload went can find the exact call. **The line is per capped copy, not per record**: a subscribe caps the snapshot and its newest page separately, and a live frame is capped once per reading client, so the same call can log more than once in one open - the call's own id is what ties the lines together. `0` serves the records whole - the setting for a reader whose changes carry patches beyond the default. A seat whose mailbox tool results ran to ~4.9 MB each served a 70 MB page that took the client ~6.7 s to settle; the cap is what makes a page's size follow its conversation rather than its tool payloads. |
| `conversation_memory_budget_bytes` | integer | `536870912` | The total retained conversation memory the transport may keep across all seats, in bytes. **The per-seat window is bounded; the total across seats is not.** Each seat's held copy - the server's in-memory copy of that seat's conversation - is capped at 64 MiB, its dispatch store at 64 MiB across its dispatches (a dispatch is one sub-agent run keyed by its `Task`/`Agent` call's tool-use id; each dispatch is kept at most 4,000 frames and 64 MiB) and its repair ring at 64 MiB beside it, but nothing bounds the sum: N seats retain N windows for the process's life. **The dispatch store** - the sub-agent frames an expanded agent row reads on demand, kept per seat and per dispatch - is charged in the same total as the copy, wire bytes plus the same 1,536 B per-message overhead, bounded per dispatch and per seat, and dropped together with the seat's copy and ring. **A dispatch store entry that holds only its call-frame witness (a dispatch's `Task`/`Agent` call frame) is evicted whole** (heaviest first) when the seat's store is still over its 64 MiB cap with no droppable frame left, subtracting its charge from the store and the total budget; a later read falls through to the sidecar, and the call frame of a kept entry is never dropped. This budget bounds the sum. When the retained bytes pass it, the least recently touched seat is evicted, its held copy, its dispatch store and its ring dropped together. The next read of that seat serves the newest window still in its ring, or seeds from the transcript when nothing was minted since the eviction; turns above the window page in from the transcript as they always do, so nothing is dropped. **The seat being served, a seat being read, and a seat whose fill is running are never evicted.** Each eviction is logged at DEBUG as `conversation_evicted`, naming the seat, the bytes, and whether a ring went; a total no seat can bring under the budget is logged at DEBUG as `conversation_budget_unmet`, naming the total and the budget. **The budget charges retained memory, not wire bytes:** a held message is charged its serde_json bytes plus a fixed 1,536 B per-message overhead for the structs, envelopes, value trees and rendered spans a copy keeps beyond its JSON, and a ringed frame is charged its JSON plus that same overhead and a 256 B frame envelope. Measured on a scratch server on 2026-12-01: heap grows by about 1.0x the held wire bytes plus 1.05 KB per held message (17.0 MB of wire reached 21.06 MB of heap; 33.4 MB reached 37.3 MB), and a seat of small messages retains 6.5-11x its wire. The default is 512 MiB, sized against a footprint target of about 0.9-1.1 GB of heap and 1.5-1.8 GB of physical footprint. The previous 1 GiB default charged wire bytes only, and a live server at it on 2026-11-30 rested at 1.8-1.95 GB of heap and 2.3-2.8 GB of physical footprint against a 687 MB boot footprint - the budget working as specced, in the wrong denomination. Eviction is the budget's release path, and a seat's ring also sheds whole on an occupant change: as two `conversation_evicted` rows ran the heap fell from 1.94 to 1.81 GB before refilling toward 1.94 across later passes, and `conversation_budget_unmet` did not occur. `0` disables the total budget: every seat's window is retained for the process's life. **The repair cache sits outside this budget and has its own bound.** A seat-range repair asks for a stretch the ring has shed, and a return asks range after range, so the transport answers the burst from one whole-transcript read for up to a second (the window bounds what the read may answer, not its retention: an expired read stands until the next insert sweeps it, and the cache's own cap bounds the memory); a held read is charged an upper bound on the bytes it may parse plus the same 1,536 B-per-message overhead as a window, the cache is capped at 128 MiB in total, and the oldest held read is evicted to stay under it. A transcript whose read charges more than the cap is not cached at all, so only the seats under it get the shared parse. Each held read is logged at DEBUG as `conversation_read_cached`, naming the seat, its charge, the cache's total, the seats evicted and why the previous lookup missed; a read the cache does not keep is logged as `conversation_read_uncached`, naming the reason. `conversation_memory_budget_bytes` is read at boot; changing it takes effect on restart. **The settled-delta cache sits outside this budget.** The transport keeps a small fixed-count cache of built `settled_turns` delta frames (`SETTLED_DELTA_CACHE`, 8 entries, bounded to the newest entries), shared across connections and cleared for a seat on a fresh insert, reseed, replace or eviction. Each entry's `turns` obey the same `more_page_cap_kb` rule pages do (the sum of the served `TurnWire` bytes; whole when `more_page_cap_kb` is 0); the encoded `SettledTurns` frame adds the JSON envelope overhead around those turns, and a single frame over the budget is still served, because the builder keeps at least one. |

The server starts no subsystem of its own - no cron scheduler, no
connector, no second gateway - so the cost of a client is the listener
and the messages. The socket carries the whole view surface: the home and
every session, a snapshot of each on subscribe with a typed patch for every
change after it, with a client's commands going back the other way. **No page is served
from here.** A client is its own program and draws everything itself; the
socket hands it data. A bind that fails is fatal on the headless binary:
with no view of its own it would serve nothing.

## `[browser]`

The server's browser: how often a host encodes frames, how good they
are, and how long a profile nobody uses stays up. Absent means every
default.

| Key             | Type    | Default | Notes                                                                                                                                                                                                                                                                                                                             |
| --------------- | ------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `fps`           | integer | `30`    | Frames encoded per second, between `1` and `120`. CEF paints at its own cadence and faster paints are coalesced to this rate before the encoder runs, so the key bounds the encode cost a watching viewer causes. A paused host - one with no viewer attached - encodes nothing whatever this is. A value outside the range fails the load (`[browser] fps must be 1 to 120`). |
| `quality`       | integer | `75`    | Lossy WebP quality for the frames between key frames, `0` to `100`. A key frame is lossless regardless: the first frame of a surface and every frame after a resize or a pause. A value over `100` fails the load (`[browser] quality must be 0 to 100`). |
| `idle_minutes`  | integer | `30`    | The idle release, on the server's clock: after this many minutes with no browser call and no viewer attached, the profile's host is closed. The close ends the host and its tabs; the cache and logins stay, and the next call starts a fresh host whose boot tab the first page call adopts. **A viewer attached or a hand-off waiting on the person holds the profile open** - the sweep skips both rather than closing a page someone is looking at. A lower does not reset the clock; the next call or attach does. **The clocks live in the server's memory**, so a restart grants every browser a fresh window. |

## `[terminal]`

The terminal one per seat: the shell it runs, how much scrollback the
model keeps, and when an idle one closes. Absent means every default.

| Key                | Type    | Default  | Notes                                                                                                                                                                                                                                                                                                                                                       |
| ------------------ | ------- | -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `shell`            | string  | `$SHELL` | The shell a seat's terminal runs. An absent key uses the person's own `$SHELL`, falling back to `/bin/zsh` on macOS and `/bin/sh` elsewhere. zsh, bash and fish get forge's OSC 133 integration, so commands and their exit codes are exact; another shell starts with no integration and the classifier says `heuristic`. An empty value fails the load (`[terminal] shell must name a shell; remove the key to use $SHELL`). |
| `scrollback_lines` | integer | `2000`   | The scrollback the server's screen model keeps, in lines. `0` keeps none. What `terminal__read` reads is bounded by this, so a seat that needs a deeper history raises it; the client's own xterm buffer is separate and bounded at 2,000.                                                                                                                   |
| `idle_minutes`     | integer | `0`      | Minutes an untouched, unattached terminal may sit before the idle clock closes it. `0` is off, which is the default: a seat's terminal lives as long as the seat. A terminal with a client attached or a hand-off waiting on the person is never closed by the clock.                                                                                        |

## `[client]`

Which of the sets forge ships a client draws with. Absent means every
name unset, which is the built-in.

| Key     | Type   | Default                                           | Notes                                                                                                                                                                                                                                                                     |
| ------- | ------ | ------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `mark`  | string | unset, drawing panes                              | The mark a client draws, by name: `panes`, `klin`, `lanes`, `f_slab`, `split`, `spine`, `grid`, `clamp`, `strike`, `nest`, `chamfer`, `tally` or `stencil_f`. A fixed set rather than a file path, so every option is one forge has drawn.                                |
| `theme` | string | unset, drawing dark                               | The palette, by name. `dark` is the only one shipped so far; a second is its own pass, since every state colour needs a treatment that stays legible on the new background.                                                                                               |
| `font`  | string | unset, drawing Fira Code for prose and code alike | The typeface, by name. Fira Code is vendored, bundled with the client and licensed OFL 1.1; `system` is the opt-out to the stacks the OS already has. `--ui` and `--mono` come from here rather than from the stylesheet, so this is the only place a typeface is chosen. |

## `[documents]`

The ceiling on one document a session hands the reader through the
`documents__hand_off` tool, and on one file's content at a revision the
review page reads for a between-hunk expansion (`file_content`): both read
under this key. Absent means the default. The directory a project's
documents default to needs no key here: a seat's documents root is the
root remembered from its launch stamp, the directory its session prompt
named, else the project's live derived root
`<config_dir>/projects/<project key>/documents` when the config directory
is absolute - admitted alongside `document_roots` and the session's own
tree; a relative `$CLAUDE_CONFIG_DIR` yields no derived documents
directory (see [`document_roots`](#document_roots)).

| Key            | Type    | Default | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| -------------- | ------- | ------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `max_size_mib` | integer | `10`    | The largest document the viewer opens, in MiB, between `1` and `190`. A read over it is refused naming the size, before any bytes are read. The review page's `file_content` read shares the ceiling and answers a flagged short read at it rather than a refusal, and caps its answer at 10,000 lines besides - which is what bounds a file of very short lines before the bytes do. `0` fails the load: a ceiling of nothing would refuse every document, which reads as a bug rather than a choice. A value past `190` fails the load too: a document crosses the socket base64-encoded, and a file read crosses as JSON lines whose escaping can cost about twice their bytes, both measured against the client socket's 256 MiB inflate bound - a document at this ceiling stays inside it, and the file read's own 10,000-line bound is what keeps the ordinary case well inside it too. |

A row's motion is not configurable. The client animates its own: the
marks move by state - the working mark turns
in 900ms and the starting one in 1500ms, and that difference is how a
reader tells them apart.

An unset name is not an error and not a fallback: it means the built-in.
A name forge does not ship fails the load with the key and the value in
the message (`ClientNameUnknown`, `client mark = "anvilish" ... names
nothing forge ships; this key picks by name, never by path`), because a
setting that is quietly ignored reads as the key not working. Like the
port checks, none of them run while the socket is disabled.

`mark`, `theme` and `font` are a client's settings rather than the
server's, and the socket carries them to a client on connect, so a
client never reads `forge.toml` for itself and the file stays the one
source of truth. The server draws none of them: the socket serves no page.

## `[usage]`

How often the background poller refreshes account usage. Absent means
the default.

| Key            | Type    | Default | Notes                                                                                                                                                                                                                                                                                                             |
| -------------- | ------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `poll_seconds` | integer | `60`    | The refresh interval, in seconds. The session page draws its 5h/7d utilization from the cache this fills, and the gateway's account selection reads it too, so the interval is an upper bound on how stale a "which account has more headroom" decision can be. `0` fails the load: a zero interval would probe continuously. |

## `[sessions]`

What happens when a durable seat - a project's own agent, or a thread with
a stored row - loses its subprocess while it is supposed to be up. Absent
means the defaults, which bring the seat back by itself.

| Key             | Type              | Default                 | Notes                                                                                                                                                                                                                                                                                                                                                                           |
| --------------- | ----------------- | ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `heal`          | boolean           | `true`                  | Whether forge restarts a dead durable seat at all. `false` starts no new attempt: a death leaves the seat failed with its diagnostic, the way a failure always did, while an attempt already scheduled still runs.                                                                                                                                                                |
| `heal_attempts` | integer           | `3`                     | How many restarts one run gets before the seat is left Failed with the last diagnostic and its project's agent is told. The minimum is `1`; `0` fails the load (`sessions.heal_attempts = 0 ... is not usable; it must name at least one restart`), because healing would be on with nothing to attempt.                                                                       |
| `heal_backoff`  | list of durations | `["5s", "30s", "2m"]`   | How long forge waits before each restart, in order. A list shorter than `heal_attempts` repeats its last interval; an empty list fails the load. A duration is digits and one unit - `ms`, `s`, `m` or `h` - and a bare number fails the load naming the key.                                                                                                                  |
| `heal_stable`   | duration          | `10m`                   | How long a restarted seat must stay up before its death count resets, so a seat that dies every few minutes still runs out of its restarts.                                                                                                                                                                                                                                    |

A durable seat is a project's own agent or a thread with a stored row. An
ad-hoc session has no row of its own, so opening its seat is what wakes it.
A despawn, a close and a forge shutdown never heal: the stop owns the seat,
and the boot re-spawn owns the return after a restart. `/exit` typed into a
durable seat does heal - a durable seat is up until it is despawned.

A thread death that heal answers is delivered to its project's agent as
one peer message, whatever the attempt then does: the time in IST with UTC
in parentheses, the diagnostic, the attempt and its outcome. A death the
stop paths own - a despawn, a close, a shutdown, an ad-hoc seat - sends
nothing. A delivery to a sleeping agent parks and lands when it wakes, like
any peer message. An orchestrator has no agent above it, so its project's row draws
`restarting (N of M)` while it is between attempts, then the seat's own
live state once it is back, or the failure with its diagnostic at the cap.

`heal_attempts`, `heal_backoff` and `heal_stable` are read at each death,
so an edit applies to the next seat that dies.

## Unknown keys

Every table rejects unknown fields, so a mistyped key fails the load
and names itself rather than parsing clean and meaning something else -
a misspelled `fallback_accounts` would otherwise read as "no
fallbacks". That covers the top level, `[[orgs]]`, `[[orgs.projects]]`,
`[[accounts]]`, `[models."<name>"]`, `[handoff]` and
`[orgs.projects.handoff]`, `[[slack]]`, `[gotify]`, `[systemone]`,
`[gateway]`, `[dictate]`, `[tts]`, `[huggingface]`, `[server]`,
`[browser]`, `[terminal]`, `[client]` and `[sessions]`.

Every retired key and section is refused like any unknown key, naming
itself as the load fails: `[plugins]` (with its `auto_update`),
`[dictate] device`, `[tts] language`, `resume_lead`, `[web]`,
`[workers]`, `[projects.<name>]`, `[selection]` and `[ui]`. `[web]`'s
listener keys
(`enabled`, `port`, `bind`) are `[server]`'s and its drawing keys
(`mark`, `theme`, `font`) are `[client]`'s; forge carries no alias for
the old name. The old `max_workers` spelling fails the same way with a
rename message naming both keys: `max_workers is now max_threads; rename
the key`.

## A complete example

```toml
# Applies to every spawned session, unless a narrower layer overrides
# the same key.
[env]
CLAUDE_CODE_AUTO_COMPACT_WINDOW = "950000"

[[orgs]]
name = "Personal"
accounts = ["Personal", "Scratch"]

  [[orgs.projects]]
  name = "forge"
  path = "~/Projects/forge"

  [[orgs.projects]]
  name = "notes"
  path = "~/Projects/notes"

[[orgs]]
name = "Work"
accounts = ["Work"]

  # Every project in the org acts in this Slack workspace; a project's
  # own [orgs.projects.slack] overrides it.
  [orgs.slack]
  workspace = "acme"

  [[orgs.projects]]
  name = "service"
  path = "~/Projects/service"
  max_threads = 4
  env_file = "~/.config/service/secrets.env"

  [orgs.projects.env]
  SERVICE_MCP_URL = "https://mcp.example/service"

  # This project's sessions run unattended for days; finish the work
  # rather than swapping the session under it.
  [orgs.projects.handoff]
  enabled = false

# The automatic session handoff: on at 85% of the window, with the first
# compaction as the backstop.
[handoff]
at_percent = 85

[[accounts]]
display_name = "Personal"
token = "personal-setup-token"
models = ["claude-opus-5", "claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Work"
token = "work-setup-token"
models = ["claude-opus-5", "claude-sonnet-5"]
provider = "anthropic"

# Talks to a local endpoint: the flat base_url and token keys carry
# the endpoint and credential; [accounts.env] stays for
# provider-behaviour extras only.
[[accounts]]
display_name = "Scratch"
provider = "codex"
base_url = "http://localhost:18765"
token = "scratch-token"
models = ["claude-sonnet-5"]

  [accounts.env]
  CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS = "1"

[dictate]
enabled = true
normalizer = true
max_capture_minutes = 30

[gotify]
url = "https://gotify.example"
client_token = "CxxxxxxxxxxxxxxxA"

[[slack]]
workspace = "acme"
token = "xoxp-xxxxxxxxxxxx"
app_token = "xapp-xxxxxxxxxxxx"
poll_seconds = 5
dm_poll_seconds = 150
thread_idle_days = 14
stale_after_hours = 24

[server]
enabled = true
port = 8790
bind = "127.0.0.1"

[client]
mark = "panes"
theme = "dark"

[documents]
max_size_mib = 10
```

## Reloading an edit

forge watches `<config_dir>/forge/forge.toml` itself, never the directory:
nothing else in that tree can trigger a reload. An atomic save (a temporary
file renamed over the path) and a sync tool's incoming change both count,
because the watch is re-armed on the path after every event. About half a
second after a burst of writes the server reads the whole file and validates
it.

A file that does not parse is rejected whole: one warning names the path and
the error, and the last good config stays live. No partial application. Once
a file is accepted, the config forge holds is the file; the table below says
which parts a running forge adopts and which wait for a restart.

Each key carries one of three classes, and `settings__index` reports the same
class the reload does:

- **live** - read on the key's next use.
- **next session** - read when a session or a connection opens; a running
  session's `/new` or `/resume` keeps its spawn env.
- **restart** - built once at boot; an edit needs a restart.

The catalogue in `crates/forge-workspace/src/settings.rs` is the one source
for all three, and a test fails when a key the loader accepts has no class.

| Table or key | Takes effect |
| --- | --- |
| `[[orgs]]` - `name`, `accounts`, `fallback_accounts`, `browser_profile`; `[orgs.slack] workspace`, `[orgs.projects.slack] workspace` | Live. The roster, pins and the next tool call read the new values. A Slack binding to a label already in `[[slack]]` applies to the next tool call. |
| `[[orgs]]` - `engine` | Next session. The next spawn of any project in the org reads it unless a project's own `engine` overrides it, a thread's row records one, or the spawn states one. |
| `[[orgs.projects]]` - `name`, `path` | Live. The roster re-reads them; a removed project leaves it, and sessions already running keep running. |
| `[[orgs.projects]]` - `model`, `permission_mode`, `max_threads`, `env`, `env_file`, `browser_profile`, `engine` | Next session. The next spawn reads them; a running session keeps what it spawned with. A `/new`, `/resume` or handoff respawn re-reads `model` and tries to re-select the seat's account from the org's pinned accounts when the bound account does not declare the re-read model or is cooling; if no account can be selected (declaring accounts still Loading after an edit, all of them cooling, the org is unknown, or no account declares the model), it keeps the bound account and logs a warning. If the project has no `model` or is no longer configured, the respawn runs no selection, keeps the bound account without a warning, and binds it to the new id even when it is cooling. When the kept account does not declare the model, the gateway refuses requests for it with 503; a kept account that declares the model still serves requests on it. Once an eligible account is Ready, a Bailed account (the last resort), or a cooled account's cooldown has ended, a `/new`, `/resume` or handoff respawn selects it. A respawn rebind moves only the gateway binding and the recorded account; the child keeps its original spawn account env, so close and restart the session to pick up a `[accounts.env]` change. For `engine`, a thread's own recorded engine or a spawn's `engine` argument outranks the key. A project added by an edit starts when you open it; an edit does not start anything by itself. |
| `[[orgs.projects]]` - `document_roots` | Live. The next document read or hand-off consults the reloaded list; the seat's cwd and configured roots come from one config snapshot, while the seat's documents root stays the root remembered from its launch stamp when present and falls back to that snapshot's live derived root otherwise. |
| `[[orgs.projects]]` - `connector` | Live. The next sweep refreshes the project's links through it, or stops asking for any when it is removed. |
| `[[accounts]]` - `display_name`, `provider`, `base_url`, `token`, `models`, `model_slugs`, `model_aliases` | Live. The pool gains or changes accounts, and retires a removed one: a retired account keeps the model declarations it had, sessions bound to it keep working on models it declares, new selections never see it, and usage probes follow the new set. A re-minted token reaches a bound session on its next request. Editing `models` or `model_aliases` affects a bound session's next request: a model its bound account no longer declares is refused with 503 and nothing is forwarded. A `/new`, `/resume` or handoff respawn re-selects the account for the project model when its bound account does not declare that model or is cooling; an account that declares the model and is not cooling stays bound (see the project `model` row above). A respawn rebind moves only the gateway binding and the recorded account; the child keeps its original spawn account env. |
| `[[accounts]]` - `env` | Next session. Folded into each account's env at load, so the next spawn carries it; a running child keeps its own environment. |
| `[env]` | Next session. Folded into each account's env at load, so the next spawn carries it. |
| `[models."<name>"]` `auto_compact_window`, `max_output_tokens`, `max_context_tokens`, `effort`, `max_thinking_tokens`, `disable_thinking` | Next session. Read on a new spawn, which stamps the new parameters; a running session's `/new` or `/resume` re-spawns on the same seat and keeps its spawn env, so close the session and start it again to pick up an edit. |
| `[models."<name>"] provider` | Live. The gateway's forward leg reads the block on its next request. |
| `[handoff]`, `[orgs.projects.handoff]` | Live. The next handoff reads it. |
| `[systemone]` | Next session. A session's systemone facade is built at spawn over the systemone client configured at that time, so a session already running keeps the facade and client it spawned with. |
| `[vault]` | Live for the shared vault session: a reload that changes the section rebuilds it, which locks it; a reload that leaves the section alone keeps it unlocked. A session's vault facade is fixed at spawn, so adding the section lifts the not-configured refusal only for a new spawn; a session already running without it keeps that refusal. |
| `[gateway] streak_count`, `streak_window_secs`, `no_reset_cooldown_secs` | Live. A reload that moved these replaces the rotation numbers; one that did not leaves the live cooldowns and streaks alone. |
| `[gateway] port` | Restart-only. Stored and named in the log; forge does not move a live listener. |
| `[server] tool_record_cap_kb`, `first_frame_cap_kb`, `more_page_cap_kb` | Live for pages, `more` and the pushed `settled_turns` turn-end delta (`more_page_cap_kb` bounds the delta's bytes and `tool_record_cap_kb` its tool records): a page read or a delta takes the new value at its next read or turn end, on a connection already open included. A live frame keeps the cap its connection read when it opened, so a reload reaches the next connection's stream rather than an open one's. |
| `[server] enabled`, `bind`, `port` | Restart-only. Stored and named in the log; forge never rebinds a live socket. |
| `[server] conversation_memory_budget_bytes` | Restart-only. The transport reads the budget when it starts; an edit is stored and named in the log, and the running process keeps the budget it booted with. |
| `[server] startup_gate` | Restart-only. The gate runs once on the boot path, before any listener binds; an edit is stored and named in the log, and the gate never runs again in the running process. |
| `[server] allowed_origins` | Live. The next socket upgrade reads the new list; connections already open are untouched. |
| `[browser]` `idle_minutes` | Live. The service reads the idle clock on every pass. |
| `[browser]` `fps`, `quality` | Next session: applies to the next browser host. A host already running keeps the encoding it was created with. |
| `[terminal]` `shell`, `scrollback_lines` | Next session: applies to the next terminal a seat opens; a terminal already running keeps the shell and screen model it was built with. |
| `[terminal]` `idle_minutes` | Live. The idle clock reads it on every pass. |
| `[client] mark`, `theme`, `font` | Live. The server pushes the whole effective config on every applied reload, and an open client re-themes, re-fonts and re-marks itself from it without a reconnect. |
| `[documents] max_size_mib` | Live. The next document read uses the new ceiling. |
| `[usage] poll_seconds` | Live. The poller adopts the new interval on its next tick. |
| `[sessions]` | Live. Each death reads the policy, so an edit applies to the next seat that dies. |
| `[dictate]` `bind`, `mode` | Live. The server reads them on every key decision; a client's key handler holds the composer record it last read, so a new occupant or reconnect refreshes what it starts from. |
| `[dictate]` `styling`, `structure`, `context` | Next session: applies to the next connection, which is when a client takes its capture axes. |
| `[dictate]` `enabled`, `models_dir`, `language`, `normalizer`, `max_capture_minutes`, `chunk_tokens`, `transcribe_model`, `cleanup_model` | Restart-only. The preflight and the engine's own configuration are built once at boot; the log names it. |
| `[tts]` `enabled`, `models_dir`, `speaking_model`, `voice`, `max_utterance_seconds` | Restart-only. The voice service and the settings it renders with are built once at boot; the log names it. |
| `[huggingface]` `token` | Live. Read at each install; a saved token applies to the next install, which happens at boot (a restart with the token saved). |
| `[[slack]]` `workspace`, `token`, `poll_seconds`, `dm_poll_seconds` | Restart-only. The client and its pump captured these when the subsystem started; the log names them. |
| `[[slack]]` `thread_idle_days`, `stale_after_hours` | Live. `thread_idle_days` is read by each sweep and `stale_after_hours` when a block is drawn. |
| `[gotify]` `url`, `client_token` | Restart-only. The `gotify__*` tools read the section on every call, so a new url or token reaches the tools at once; the stream pump captured its connection when it started and keeps it until a restart. A change is stored and the log names it. |

**A running session is never reconfigured.** Its account and model (except when the gateway's own rotation moves the account off an exhausted one, when a `/model` change rebinds the gateway binding to an account declaring the chosen model - the child's model changes through the CLI's `set_model` control request, its spawn env unchanged, and the previous binding is restored, or the segment unbound when the switch had bound an unbound one, if the switch is refused or the CLI rejects the model - or when a `/new`, `/resume` or handoff respawn re-evaluates the account and re-reads the model against the project's current `model`; see the reload table), permission mode, cwd and child environment stay what they spawned with; the credential itself is resolved per request, so a re-minted token for that same account applies at once. To pick up a changed variable, `[models]` parameter, or account env, close that session and start it again.

## What forge does at startup

`forge <PROJECT>` opens the named project. The name must match a
project's `name` exactly.

**Preflight runs first on every route.** It resolves every
`[[accounts]]` entry and, when `[dictate]` is on, fetches and loads the
dictation models, then hands over to wherever you were headed: the
project picker for `forge`, straight into that project's chat for
`forge <PROJECT>`. It is shown once per run.

When `[dictate]` is on, boot also reads the cached model catalogue and
refreshes it in the background - fetching the feed the dictation-models
page reads - when the cache is older than a day or absent. That refresh
never holds the boot path: it lands as an update on the page's own
subscription, and a `forge.toml` with dictation off fetches nothing.

Nothing spawns until every account has settled, because the walk that
picks a session's account reads each one's state.

**A bailed account does not stop forge from starting.** `Ready` and
`Bailed` both count as settled, so preflight completes: the row names
the failure and the pollers keep re-probing it. The walk still keeps a
bailed account as a last resort, and picks one when nothing else in the
pin declares the project's model - which is why the project row stays
clickable. Fix that account's auth, or remove its `[[accounts]]` block; the
edit applies to new work, and an auth repair reaches a running session on its
next request. The screen names both.

On a launch with no project named, every project whose orchestrator was left
open still spawns its orchestrator session in the background, resuming the
session forge stored for it unless the launch passed `--new`, but none of
them is focused: you pick one from the picker to enter chat. A project
closed from the pane stays shut, and a project whose orchestrator never spawned
has nothing to reopen.

The first launch on a build that stores this state seeds every existing
orchestrator row as open, because rows written before it carry no state. That one
launch therefore reopens every project whose orchestrator had ever spawned,
including a project that had been closed by an earlier build; from then
on the state is explicit. An orchestrator that was working when forge stopped -
a chat turn in flight,
a prompt queued for the CLI, or background work (subagents or background
bash) the CLI was still reporting - is handed one restart note as its first
turn: the note says whatever was in progress when the session restarted may
have been interrupted and is no longer tracked, so the seat checks its state
and output before relying on it, and it sends the seat to the project handoff
and the task board to continue where it left off. An orchestrator that was
idle is resumed with nothing, and a `--new` launch sends no note at all.
A row this build writes says `working` where an older build wrote `in_turn`;
a build from before this change cannot read those rows. An ordinary launch on
that older build leaves those seats shut and their threads un-spawned, and
leaves the rows untouched, so reinstalling this build brings them back. A
launch that names the project with `--new` on the older build starts that
project's orchestrator fresh over its unreadable row: the fresh spawn reads no
existing record from the row and writes a new one, dropping the stored session
id and the `working` state. A thread row that says `working` is unreadable
too, so that launch skips the thread and leaves its row untouched, with its
stored session id and `working` state intact (reinstalling this build brings
that thread back); a readable thread starts fresh as under any `--new`.
Reinstall this build before launching that project: an ordinary launch on
this build reopens the seat and keeps its stored session id, while a `--new`
launch mints and records a fresh id on either build.

What was open is therefore what is warm when you arrive; it is not what
you land on.

The socket comes up on `[server] bind:port` during the same boot, unless
`[server] enabled` is false.

## Config versus state

`forge.toml` is the config half. forge re-reads it on a change, and its
writers - the settings host tools - go through one path: a temp file in the
same directory, validated by this loader,
renamed over the path, with an agent's edit held for the reader's approval
first. Nothing else in forge writes it, which keeps it safe to sync between
machines.

Everything mutable lives in one embedded redb database per config dir, at
`<app-support>/stores/<hash-of-config-dir>.redb` (a SHA-256 of the config
dir's path, so a second config dir on the machine owns its own state; the
single-instance lock keys on a separate digest): durable crons and the
schedules their fired prompts came from (the pairing a reloaded chat row
titles itself by), Gotify subscriptions, Slack
subscriptions, the sweep watermarks and the own-post ledger beside them,
the session
identity per project and label - the orchestrator's and every thread's, which is
what brings a thread back after a restart - review
threads, the
per-account usage cache, cached model pricing, and the usage scan's
per-file token summaries.

Dictation keeps four things outside the database, all machine-local
and never synced: each take's audio and transcripts, as plain files
under `<app-support>/dictate-diagnostics/` - voice recordings outside
the database - the existing read-aloud recordings under
`<app-support>/dictate-read-aloud/`, the one corpus a bench can score on
words that are known (they stay and the dictate sweep still scores them;
nothing records new ones through the client), the record of verified model
digests under `<app-support>/dictate-digests/`, which is what lets a boot
over unchanged models skip re-hashing them, and the last fetched model
catalogue under `<app-support>/dictate-catalogue/`, which is what lets the
boot resolve a config-keyed model through the feed without fetching it
again.

`<app-support>` is `~/Library/Application Support/forge` on macOS
and `$XDG_DATA_HOME/forge` on Linux.

The single-instance lock lives under the same base, at
`<app-support>/locks/<hash>.lock`, where the hash is derived from the
config directory path.

Neither belongs in a synced config directory. The database churns
constantly and redb's binary file cannot be merged by a file syncer.
The lock is worse: `flock` binds to the inode rather than the path, so
a sync tool that replaces the file by rename would swap the lock out
from under a running forge on another machine, and a second instance
could then start against the same config directory.

One forge process owns one config directory. A second is normally
refused at boot, naming the holder's PID when it can read one. The
guard is best-effort: if the lockfile cannot be created or locked,
forge warns and starts anyway. See
[Single instance per config directory](./architecture.md#single-instance-per-config-directory).
