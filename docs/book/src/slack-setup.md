# Slack setup

forge's Slack connector acts in a workspace through a Slack app that carries a
user token. A user token acts in exactly one workspace, so create one app per
workspace and install it as the person forge should act as: every message,
edit, reaction and upload forge sends appears as that user.

forge receives Slack events over Socket Mode when the entry names an
app-level token, and reaches the Web API for everything it sends or reads.
Polling stays on either way: a socket delivers only while it is connected, and
Slack does not replay events after a disconnect, so the sweep is the backfill
for whatever a disconnection or a restart missed, and for a message whose
handling failed. A delete or a reaction has no backfill: it exists only in its
event, so a failed handling of one is lost.

## Create the app

1. Open [api.slack.com/apps](https://api.slack.com/apps), choose **Create New
   App**, then **From an app manifest**, and pick the workspace.
2. Paste the manifest below and create the app. It is a granular app with
   exactly these user scopes; the table after it says what each one covers.
3. Install the app to the workspace, as the account forge should act as. Make
   sure that account is a member of every channel the connector should see:
   the conversation listing covers only the conversations that user belongs
   to. A public conversation a session subscribes to by id is still read when
   the user never joined it, and a followed thread stays swept after the user
   leaves a public conversation, or for as long as the token can still read
   it; leaving a private conversation removes that access.
4. Open the app's **OAuth & Permissions** page and copy the **User OAuth
   Token**. It starts with `xoxp-`. That is the token forge reads, not a bot
   token (`xoxb-`).
5. Open **Basic Information**, find **App-Level Tokens**, and generate one
   with the `connections:write` scope. It starts with `xapp-`. This is the
   credential that opens the Socket Mode connection; it acts for the app, not
   the user, so it can read nothing else.

```yaml
display_information:
  name: forge
  description: forge's Slack delivery
  background_color: "#1a1a1a"
features:
  app_home:
    home_tab_enabled: false
    messages_tab_enabled: false
    messages_tab_read_only_enabled: true
oauth_config:
  scopes:
    user:
      - bookmarks:read
      - channels:history
      - channels:read
      - chat:write
      - files:read
      - files:write
      - groups:history
      - groups:read
      - identify
      - im:history
      - im:read
      - mpim:history
      - mpim:read
      - pins:read
      - reactions:read
      - reactions:write
      - search:read
      - search:read.public
      - users.profile:read
      - users:read
settings:
  event_subscriptions:
    user_events:
      - message.channels
      - message.groups
      - message.im
      - message.mpim
      - reaction_added
      - reaction_removed
  socket_mode_enabled: true
  token_rotation_enabled: false
```

Edits and deletes arrive as subtypes of the four `message.*` events, so they
need no subscription of their own: `message_changed` carries an edit and
`message_deleted` a delete. An app installed before `reaction_removed` was in
this manifest keeps delivering added reactions; reinstall the app to receive
removals.

`token_rotation_enabled` stays off because forge reads a static token from
`forge.toml` and has no refresh path; with rotation on, Slack would expire a
token forge cannot renew.

## What each scope authorises

These are the Slack Web API calls the connector makes, and the scope each one
needs. The `slack__*` names are the
[host tools](./architecture.md#the-host-native-tool-families) an agent
calls in a forge session (forge's own tools, declared to the engine and
answered by the host).

| Scope | Call | What forge uses it for |
| --- | --- | --- |
| `bookmarks:read` | `bookmarks.list` | `slack__bookmarks` |
| `channels:read` | `users.conversations` | `slack__list` and the background sweeps: the public channels the user belongs to |
| `channels:history` | `conversations.history`, `conversations.replies` | `slack__history`, `slack__replies` and the background sweeps in public channels |
| `groups:read` | `users.conversations` | `slack__list` and the background sweeps: the private channels the user belongs to |
| `groups:history` | `conversations.history`, `conversations.replies` | `slack__history`, `slack__replies` and the background sweeps in private channels |
| `im:read` | `users.conversations` | `slack__list` and the background sweeps: the user's DMs |
| `im:history` | `conversations.history`, `conversations.replies` | `slack__history`, `slack__replies` and the background sweeps in DMs |
| `mpim:read` | `users.conversations` | `slack__list` and the background sweeps: the user's group DMs |
| `mpim:history` | `conversations.history`, `conversations.replies` | `slack__history`, `slack__replies` and the background sweeps in group DMs |
| `channels:read`, `groups:read`, `im:read`, `mpim:read` | `conversations.info` | the class lookup for a classless event (a reaction, or a delete whose message is gone) when the listing does not name the conversation: one bounded call, per conversation |
| `chat:write` | `chat.postMessage`, `chat.update`, `chat.delete` | `slack__post`, `slack__edit`, posting an attachment |
| `reactions:write` | `reactions.add`, `reactions.remove` | `slack__react` |
| `files:read` | `files.info`, the authenticated GET of a private file's bytes | resolving and fetching a file for `slack__attachment` |
| `files:write` | `files.getUploadURLExternal`, `files.completeUploadExternal` | uploading a file with `slack__attachment` |
| `search:read` | `search.messages` | the mention search, the thread probe (a periodic search for threads the user started) and `slack__search` |
| `search:read.public` | none yet | Slack's Real-time Search family (`assistant.search.context`, `assistant.search.info`); forge does not call it |
| `users:read` | `users.info`, `users.list` | author names, `slack__user`, `slack__users` |
| `pins:read` | `pins.list` | `slack__pins` |
| `identify` | `auth.test` | the boot identity proof behind `slack__me` |
| `reactions:read` | none | the `reaction_added` and `reaction_removed` subscriptions above; no Web API call reads reactions, so this scope is only what the events require |
| `users.profile:read` | none yet | Slack's profile read (`users.profile.get`, `team.profile.get`); forge reads author names through `users.info` and `users.list` under `users:read` |

`identify` is added automatically to a user-token app; it is the legacy scope
that lets the token identify itself and use the Web API, which is what
`auth.test` does. Keep the three scopes marked `none yet`: `reactions:read` is
what the `reaction_added` subscription above requires, `users.profile:read` is
the read-only profile scope Slack names for the profile reads, and
`search:read.public` covers Slack's Real-time Search family
(`assistant.search.context`, `assistant.search.info`), which forge does not
call.

## Where the token goes

`forge.toml` lives at `<config_dir>/forge/forge.toml`, where `<config_dir>` is
`$CLAUDE_CONFIG_DIR` when it is set and `~/.claude` otherwise. It takes one
`[[slack]]` entry per workspace, each with a distinct workspace label and its
token:

```toml
[[slack]]
workspace = "Work Slack"
token = "xoxp-..."
app_token = "xapp-..."

[[slack]]
workspace = "Service Alerts"
token = "xoxp-..."
# No app_token: this workspace is polling-only.
```

The tokens sit in `forge.toml` in cleartext at the file's own permissions, so
anyone who can read that file can act as that user in Slack and open that
app's socket.

A session acts in the workspace its project binds. An org binds one for all
its projects, and a project can bind its own:

```toml
[[orgs]]
name = "Work"
# The org's provider account pool; unrelated to Slack.
accounts = ["Work"]

  [orgs.slack]
  workspace = "Work Slack"

  [[orgs.projects]]
  name = "service"
  path = "~/Projects/service"

  [orgs.projects.slack]
  workspace = "Service Alerts"
```

A project's binding wins over its org's. The binding keys and every entry key
are documented in the [forge.toml reference](./configuration.md#slack). A
binding that names no `[[slack]]` entry fails the load with `no [[slack]]
workspace named '<label>'; configured: ...`, listing the labels that exist.
Removing an entry that an org or project still binds is refused the same way,
so repoint or remove the binding first. A project with no binding, and an org
with none, still gets all 15 `slack__*` tools: every call that resolves a
workspace answers the refusal naming the keys to add, `no Slack workspace is
bound to <org>/<project>; add [orgs.slack] workspace = "<label>" to the org, or
[orgs.projects.slack] workspace = "<label>" to the project in forge.toml`.
`slack__unsubscribe` is the one tool that never resolves a workspace: it acts
on a subscription id and answers `no subscription with id <id> in this
project` when the project has none.

An entry's `workspace`, `token` and `app_token`, and its `poll_seconds` and
`dm_poll_seconds`, are read once at start. Adding, renaming or removing an
entry, changing its label or token, and re-minting a token in place all take
effect only after forge restarts; `thread_idle_days` and `stale_after_hours`
apply live. Restart by stopping the running forge process and starting it
again with `forge`. Until then, a binding to a newly added entry answers `the
[[slack]] workspace '<label>' is bound but not live; a [[slack]] entry added
or renamed since boot needs a forge restart`; when the entry you added is the
file's first, there is no loaded workspace to name, and every call that
resolves a workspace answers `no Slack workspace configured in forge.toml
[[slack]]`.

## What starts delivery

Two things start delivery.

A subscription does. `slack__subscribe` covers the whole DM class
(`direct_messages: true`), mentions (`mentions: true`), or named conversations
with a mode (`conversations`, each `all` or `mentions`: `all` delivers every
message in the conversation, and `mentions` only those that name the user). A
mention subscription sees mentions anywhere the user can see - public channels
they are not in and every conversation they are in, but not private channels
they are not in - though search lag means a mention is not instantaneous. The
DM class is every DM in the workspace, group DMs included. `slack__list` shows
the subscriptions you hold; `slack__unsubscribe` removes one by its
subscription id.

A post into a thread does too: posting or uploading into a thread joins the
session as a participant, so the session keeps receiving that thread's replies
with no subscription.

Once a workspace has a subscription or a followed thread, forge starts a pump
for it:

- with an `app_token`, a Socket Mode connection opens and stays open. A
  message, edit, delete or reaction that arrives on it is handed to the
  subscription that wants it as soon as Slack sends it - typically within a
  second or two. Deletes and reactions reach the session this way and through
  no other path: polling cannot see either. An edit also arrives here, and
  the sweep can see one whose message is still inside the page it reads. The
  connection redials with bounded backoff when Slack closes it, and nothing
  is replayed after a disconnect, so the sweeps below stay as the backfill;
- a named conversation is swept on `poll_seconds`;
- with a DM target subscribed, every other DM in the workspace is swept on
  `dm_poll_seconds` - a DM a conversation subscription already names stays on
  `poll_seconds`;
- with a mention target subscribed, the mention search runs: a periodic
  `search.messages` for messages that name the user;
- with a mention target subscribed, the thread probe also runs every 60
  seconds, searching for threads the user started and following them for each
  mention subscription's owner;
- a followed thread keeps its conversation swept after the subscription that
  anchored it is removed.

A followed thread is one forge keeps reading after the message that anchored
it: a thread with replies in a swept conversation, one a mention or the thread
probe found, or one a session posted into. One with nothing new for
`thread_idle_days` is dropped; a thread the user is in - they replied in it, or
one of its replies names them - gets four times that window.

A delivered mention changes the subscriptions. For the first mention
subscription in the workspace, forge adds a conversation subscription in `all`
mode unless that owner already names the conversation in some mode; an
existing `mentions`-mode watch is left as it is. For every mention
subscription, it also follows the thread the mention belongs to, when the hit
has one. So for the first mention subscriber the conversation, when it is one
of the user's own conversations, shows in `slack__list` as subscribed; a public
channel the user never joined has no row there, though the sweep reads it and
the followed thread's replies reach the subscribers who followed it.

Subscriptions from the orchestrator and from durable threads are stored and survive a
restart; one created by an ad-hoc thread with no persisted row lives in memory
only, and is gone at the next start. Followed threads are stored durably too.

Every write is held for the person's approval before it is sent, because the
token is theirs: a post, edit, delete, reaction or upload appears as a card in
the composer's dock, with verbs that name the act - `Post` and `Do not post`
for a post, `Apply edit` and `Do not apply` for an edit, `Delete` and `Keep
it`, `React` and `Do not react`, `Unreact` and `Do not unreact`, `Upload` and
`Do not upload`. See [the ask's dock](./ui/client/composer.md#the-asks-dock).

## Verify the token

```bash
export SLACK_USER_TOKEN=xoxp-...
curl -sS -H "Authorization: Bearer $SLACK_USER_TOKEN" https://slack.com/api/auth.test
```

An installed token answers `"ok": true` with the `team`, `team_id`, `user`,
`user_id` and `url` it acts as. `"error": "invalid_auth"` means the token is
wrong or revoked; `"error": "missing_scope"` names the scope the app still
lacks.

The app-level token answers the same way through `apps.connections.open`,
which mints a websocket URL:

```bash
export SLACK_APP_TOKEN=xapp-...
curl -sS -H "Authorization: Bearer $SLACK_APP_TOKEN" -X POST https://slack.com/api/apps.connections.open
```

A `"ok": true` with a `"url"` means Socket Mode will connect. A token without
the `connections:write` scope answers `missing_scope`; a token from another
app answers `invalid_auth`.

Forge side, in a session whose project is bound to the workspace, `slack__me`
answers the same identity: the `[[slack]]` label, the team, the user and the
user id. At boot forge makes the same `auth.test` call and logs
`slack workspace verified` with the workspace, team and user; a failure logs
`slack auth.test failed` and is retried in the background. Until the user id
resolves, the conversation sweep, the DM sweep, the mention search and the
thread probe all keep ticking but skip their passes, so the background sweeps
deliver nothing. The socket connects regardless, but it delivers no event
until the id resolves: its mention matching and its own-message checks both
read it.

With an `app_token`, the socket logs `slack_socket_connected` when it is open
and `slack_socket_reconnecting` with the reason and the retry delay when it
closes. A failed `apps.connections.open` logs `slack_socket_open_failed` with
Slack's error - `invalid_auth` for a wrong or revoked app token,
`missing_scope` for one without `connections:write`.

The boot log is at `<app-support>/logs/forge.log`, which is
`~/Library/Application Support/forge/logs/forge.log` on macOS, or at the path
`--log-file` names.
