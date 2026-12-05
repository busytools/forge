# Slack setup

forge's Slack connector acts in a workspace through a Slack app that carries a
user token. A user token acts in exactly one workspace, so create one app per
workspace and install it as the person forge should act as: every message,
edit, reaction and upload forge sends appears as that user.

The app-level token and the user-event subscription in the manifest below are
not consumed by forge yet; they belong to the unshipped Socket Mode cut.

## Create the app

1. Open https://api.slack.com/apps, choose **Create New App**, then **From an
   app manifest**, and pick the workspace.
2. Paste the manifest below and create the app. Its user scopes are granular;
   the table after it says what each one covers.
3. Install the app to the workspace. Install it as the account forge should
   act as, and make sure that account is a member of every channel the
   connector should see: it reads only the conversations that user belongs to.
4. Copy the **User OAuth Token** from the install page. It starts with
   `xoxp-`. That is the token forge reads, not a bot token (`xoxb-`).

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
  # For the unshipped Socket Mode cut: forge does not consume this yet.
  event_subscriptions:
    user_events:
      - message.channels
      - message.groups
      - message.im
      - message.mpim
      - reaction_added
  # For the unshipped Socket Mode cut: forge does not consume this yet.
  socket_mode_enabled: true
  token_rotation_enabled: false
```

## What each scope authorises

These are the Slack Web API calls the connector makes, and the scope each one
needs:

| Scope | Call | What forge uses it for |
| --- | --- | --- |
| `bookmarks:read` | `bookmarks.list` | `slack__bookmarks` |
| `channels:read` | `users.conversations` | the public channels the user belongs to |
| `channels:history` | `conversations.history`, `conversations.replies` | message sweeps and thread walks in public channels |
| `groups:read` | `users.conversations` | the private channels the user belongs to |
| `groups:history` | `conversations.history`, `conversations.replies` | message sweeps and thread walks in private channels |
| `im:read` | `users.conversations` | the user's DMs |
| `im:history` | `conversations.history`, `conversations.replies` | message sweeps and thread walks in DMs |
| `mpim:read` | `users.conversations` | the user's group DMs |
| `mpim:history` | `conversations.history`, `conversations.replies` | message sweeps and thread walks in group DMs |
| `chat:write` | `chat.postMessage`, `chat.update`, `chat.delete` | `slack__post`, `slack__edit`, posting an attachment |
| `reactions:write` | `reactions.add`, `reactions.remove` | `slack__react` |
| `files:read` | `files.info`, the authenticated GET of a private file's bytes | resolving and fetching a file for `slack__attachment` |
| `files:write` | `files.getUploadURLExternal`, `files.completeUploadExternal` | uploading a file with `slack__attachment` |
| `search:read` | `search.messages` | the mention sweep and the thread probe |
| `search:read.public` | `search.messages` | the public-channel half of the same search |
| `users:read` | `users.info`, `users.list` | author names, `slack__user`, `slack__users` |
| `pins:read` | `pins.list` | `slack__pins` |
| `identify` | `auth.test` | the boot identity proof behind `slack__me` |
| `reactions:read` | none yet | the `reaction_added` subscription above; no Web API call in the current tree uses it |
| `users.profile:read` | none yet | Slack's profile read (`users.profile.get`, `team.profile.get`); forge reads author names through `users.info` and `users.list` under `users:read` |

Slack adds `identify` to a user-token app automatically; it is the legacy scope
that lets the token identify itself and use the Web API, which is what
`auth.test` does. `reactions:read` serves the `reaction_added` subscription of
the unshipped Socket Mode cut above, and `users.profile:read` serves Slack's
profile read; no Web API call in the current tree uses either.

## Where the token goes

`forge.toml` takes one `[[slack]]` entry per workspace, each with a distinct
label:

```toml
[[slack]]
workspace = "Work Slack"
token = "xoxp-..."
```

A session acts in the workspace its project binds. An org binds one for all its
projects, and a project can bind its own:

```toml
[[orgs]]
name = "Work"
accounts = ["Work"]

  [orgs.slack]
  workspace = "Work Slack"

  [[orgs.projects]]
  name = "service"
  path = "~/Projects/service"

  [orgs.projects.slack]
  workspace = "Service Alerts"
```

A project's binding wins over its org's, and a project with neither has no
Slack tools. The remaining keys (`poll_seconds`, `dm_poll_seconds`,
`thread_idle_days`, `stale_after_hours`) and their defaults are in the
[forge.toml reference](./configuration.md#slack).

A new or renamed `[[slack]]` entry is read at the next start. While forge is
running, a binding to one answers that the workspace is "bound but not live",
so restart forge once after adding the entry.

## Verify the token

```bash
export SLACK_USER_TOKEN=xoxp-...
curl -sS -H "Authorization: Bearer $SLACK_USER_TOKEN" https://slack.com/api/auth.test
```

An installed token answers `"ok": true` with the `team`, `team_id`, `user`,
`user_id` and `url` it acts as. `"error": "invalid_auth"` means the token is
wrong or revoked; `"error": "missing_scope"` names the scope the app still
lacks.

Forge side, in a session whose project is bound to the workspace, `slack__me`
answers the same identity: the `[[slack]]` label, the team, the user and the
user id. At boot forge makes the same `auth.test` call and logs
`slack workspace verified` with the workspace, team and user. A failure logs
`slack auth.test failed` and is retried in the background; the mention stream
stays down until it succeeds, while the conversation sweeps keep running.

## What the connector does with it

For each bound workspace forge sweeps the conversations the user belongs to on
`poll_seconds` and the DM class on `dm_poll_seconds`, and searches for mentions
of the user through `search.messages`. Posts, edits, deletions, reactions and
uploads are held for the user's approval before they are sent, because the
token is theirs. Subscriptions choose what is delivered into which project;
see the [forge.toml reference](./configuration.md#slack).
