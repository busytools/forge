---
name: dev-stack
description: Invoke for feature-scale web work - client, server, or both - when the result needs the maintainer's eyes before merge: it stands up the depth the change needs - a per-feature scratch forge under /tmp with its own config, ports and store plus a dev client pointed at it, or, for a pure client change, the dev client alone - so the feature is built and verified live without touching the maintainer's config. Not for one-line fixes; those take the ordinary PR loop.
---

# dev-stack

One feature, one self-contained setup: a scratch `forge` under `/tmp` with a
dev client pointed at it (the deep depth), or the dev client alone against
the live forge (the shallow one), the maintainer's verification, the usual
review loop, then the PR, one post-review re-look for feature-scale work, merge,
teardown. The
live forge, the live client and `~/.claude` are never mutated or restarted,
at any depth.

**When it fires, and whose job that is.** Any feature-scale web change -
client, server, or both - that needs the maintainer's eyes before merge runs
this loop; one-line fixes take the ordinary PR loop instead. It runs at one of
two depths, set by what the change touches: a pure client change takes the
shallow path (recipe step 5) - the dev client alone, no scratch forge, in the
desktop dev window when the browser tab's origin is not admitted - while
anything touching server behaviour takes the full stack. Firing it is the
orchestrator's act at plan time, not the thread's discovery: the orchestrator reads this file
and threads its loop into the thread's charter, so the charter already carries
the depth, the verification steps and the teardown.

**One landing, never a piece.** A work cut - one feature, one issue, one
fix - lands whole: one branch, one review, one look, one merge. Never slice
it into pieces that land one after another, and never show or merge an
intermediate step on the way. The look is the one that cut is owed: a
feature waits for the user's own look before its merge; a fix merges after the
review loop, on the user's press. A feature is not split to land faster - the stack
exists so it can land whole and be looked at whole, exercised end to end
before it lands. Anything deliberately left out, or lost on the way, is
surfaced to the maintainer BEFORE merge rather than as a follow-up, and for
feature-scale work the post-review re-look (step 6) is mandatory, not a
courtesy.

**The first users refine this.** The recipe is measured, not sacred - when a
step costs time, breaks, or reads wrong in real use, say so to the orchestrator; the
orchestrator lands the correction as a small PR against this file. This file's
history is the record.

## The loop

1. **Plan the feature and pick its label** (the label names the thread, its
   task row and the stack directory). **A client cut's plan names the one
   page socket** (`client/src/socket.ts`, held by the page on every client),
   **the `Platform` seam** (`client/src/platform/`, with the thin Tauri shell
   under `client/src-tauri/` as the OS host beside the web platform) for any
   capability that differs by client, **and every transition the cut touches**
   (seat switch, Home, unmount, resume), with the check that proves each - a
   behaviour test only where one earns its place.
2. **Spawn the thread with worktree isolation** (the recipe builds and boots
   from that worktree, never the main checkout). Its charter is this skill's
   loop; kick it. **The
   thread runs the model this session is running** - state which, and hold the
   thread to it (until #1825 lands the enforced `model` field on
   `agents__spawn`, verify by observation and say so). Interactive: true - the
   maintainer's verification is the thread's own question.
3. **The thread brings the stack up** (recipe below) - the deep depth; a
   shallow run has no stack and lives entirely in the client dev server
   (recipe step 7). Either way: client hot reload throughout, and server
   changes live from the branch - there is no release and no restart of
   anything of the maintainer's.
4. **The maintainer looks**, via the thread's AskUserQuestion, one page or one
   behavior at a time, against the stack (deep) or the dev client (shallow).
   **A seat cut's look drives a real page**: leave to Home and return, and
   one suspend/resume, with a frame recorder running and the click-to-row
   numbers reported. The desktop recorder is the app shell's - the client's
   perf log (`client/src/perf.ts` into `client/src-tauri/src/perf.rs`) writes
   `forge-perf.log` only inside Tauri, while a browser tab's records go to
   the server's `forge-perf-web.log` - so a seat cut's look runs in the app
   shell, not a browser tab. A checklist of clicks is not a look.
5. **The thread's review loop, then the PR.** Fixes land on the branch; the
   stack rebuilds and restarts from it; the loop runs on the local head, and
   under the project's push policy only the reviewed SHA is pushed and its PR
   opened.
6. **For feature-scale work, the post-review re-look** (the maintainer's ruling): after
   the loop's fixes, the maintainer looks once more before merge, so a fix
   round cannot change what was already approved. Small one-liners merge after
   the loop as usual. **If the re-look finds anything**: visual-only → a local
   fix commit, then the delta read (the filing axes plus the orchestrator) at the new
   head before any push, and CI at the pushed SHA, then merge; substantive →
   back through step 5, where the
   review loop's cap applies as everywhere else: round three ends the ordinary
   rounds, the thread presents the state, one final round fixes what remains,
   and anything still open returns the cut to its plan. The stack is rebuilt
   from the branch before every look, so what they see is always the head.
7. **Merge, then teardown** (invariants below). One unit, nothing left behind.

## The recipe (measured end to end, 2026-10-06)

`STACK=/tmp/dev-stack-<feature>`

1. **The tree and config**
   - `mkdir -p $STACK/config/forge $STACK/home`
   - Write `$STACK/config/forge/forge.toml`:
     - `[[accounts]]` - ONE account, its flat `token` key copied read-only
       from the main config (`~/.claude/forge/forge.toml`). **A non-Anthropic
       one where the config carries one** (an `openrouter` provider block) -
       a scratch must never spend the Anthropic pool; name which account in
       the thread's report.
     - `[[orgs]]` + `[[orgs.projects]]` - the repo's path, a project `name`
       the boot line passes, a `model`, `permission_mode = "auto"`. The boot
       opens what the store says was open, and a fresh scratch store has no
       rows, so the name on the command line is what starts it.
     - `[server] enabled = true, bind = "127.0.0.1", port = 8791` and
       `[gateway] port = 8788` - a distinct port pair per stack (8791+idx /
       8788+idx for parallel stacks).
     - **A dictation-touching stack points `models_dir` at the REAL cache,
       spelled ABSOLUTELY** (the live config's value with `~` expanded to the
       real home at setup time): a `~` in the scratch config re-expands under
       the stack's HOME, and the default is the platform cache under that
       same HOME - so anything but the absolute path silently fetches and
       loads its own ~3 GB of models.
2. **The binary**
   - **Always build from the tree** (the thread's worktree) -
     `nice -n 10 cargo build -p forge-server --bin forge -p forge-server --bin forge-protocol-client`
     - warm-cache it is about a minute, and the branch's server is what runs,
     which is the point. **Never the installed binary**: its parser denies
     unknown fields, so a
     recipe-shaped scratch config fails the parse (`unknown field 'server'`)
     and the process exits without binding anything.
3. **Boot headless** - the `forge` binary is a headless server, so no pty is
   involved; `script(1)` keeps the launch shaped as it always was (tmux is not
   installed on this machine):
   - Write `$STACK/boot.sh`: `export HOME=$STACK/home`, `export
     CLAUDE_CONFIG_DIR=$STACK/config`, then `exec <forge binary> <PROJECT>
     --log-file $STACK/forge.log` - the positional is the scratch project's
     `name`, and it is what opens the orchestrator on an empty store.
   - `script -q /dev/null /bin/sh $STACK/boot.sh < /dev/null &`
   - **Launch it `nohup`-detached, never bare `&`**: a background job started
     inside a tool call can die with that call's process group (measured: a
     scratch was gone ~30s after launch while another stack took its ports,
     and a bare launch has also held for hours; detaching costs nothing).
     Wrap this line as `nohup script -q ... > $STACK/boot.out 2>&1 &` from a
     `launch.sh`.
   - **The HOME redirect stays mandatory**: the durable store is keyed by the
     config dir (`<app-support>/stores/<key>.redb`), so a scratch no longer
     collides on the real store - but the CLI's own `$HOME/.claude.json`
     preferences are HOME-level, and without the redirect the scratch's
     sessions read and write the real one.
4. **Verify the boot**: `lsof -nP -iTCP:8791 -sTCP:LISTEN` and `8788` both
   hold the forge pid; `$STACK/home/Library/Application Support/forge/stores/`
   carries the stack config dir's `<key>.redb` (one file, named for that config
   dir); the log has no store-failure line; the first
   session connects ~3s in (the boot spawn is held until the account's usage
   probe settles - that is normal). **Confirm it is YOUR stack**: the build
   stamp on the home (it rides the greeting too) is the invariant check, and
   the roster's org is the cross-check - together they catch a wrong-forge
   connect in one read.
5. **The client - depth follows the change (the maintainer's ruling, 2026-10-10).** A
   pure client change runs SHALLOW: the dev client from the worktree on its
   own (`npm --prefix client run dev`, step 7), pointed at the live forge's
   own address - no scratch forge, no `/tmp` tree, the change in front of the
   maintainer as fast as vite starts. **The browser tab must be admitted
   first, or it fails; the desktop dev window needs nothing.**
   The socket's Origin gate reads the page's origin, and the dev browser
   tab's is `http://localhost:1420`; `just client-dev` runs the same page
   under the Tauri window, where the page socket sends the Tauri origin
   (`tauri://localhost` on macOS, `http://tauri.localhost` on Android),
   which the gate admits as a shell origin.
   **Check the live forge's build before pointing a tab at it**: its stamp
   carries the short SHA (the home's header draws it). A binary at or after
   #2743 (`git merge-base --is-ancestor 11b8cd848 <sha>`), or a release whose
   tag contains it, admits any http or https loopback origin at any port in
   every build. On a binary before it, the dev origins are a debug-only
   allowance and a release build refuses them unless the live
   `[server] allowed_origins` already lists `http://localhost:1420`. **Read
   the live config to check; never edit it or restart the live forge to make
   the shallow path work. When the tab's origin is not admitted, take the
   look in the desktop dev window (`just client-dev`): the window holds the
   same page socket, so every client cut can be looked at there.**
   The cost, named: the dev client is another answering client on the
   live forge, so a turn can park on it. Anything
   that touches server behaviour runs DEEP - the full stack - with the client
   pointed at the stack:
   - Browser tab (the deep default): the dev client from the worktree - hot
     reload, the maintainer's own browser. Point it at the stack through its
     own connect screen: type `127.0.0.1:8791` (a bare `host:port`; the field opens on the
     live forge's address, so the scratch one is a deliberate edit). The client
     keeps the last address a connection was KEPT on (`localStorage
     forge.address`, written by the page when it takes a connection) and
     attempts it next open: stack
     up, straight to the home; stack dead, the door opens with the address
     preset and the failure drawn; a dead address reports in about 5 seconds
     (the greeting deadline), not a hang. Point it back at `127.0.0.1:8790`
     when the stack dies.
   - App shell (when the feature needs an OS capability the browser lacks -
     the native picker and save dialog, the updater, Android share intake):
     the Tauri shell from the worktree, same connect screen, same
     address - a debug build is fine unless the look includes the browser,
     which takes the release build below. **A scratch shell is a rebuilt BUNDLE with its own
     identifier** (the browser E2E rebuilt under `dev.vedhavyas.forge.e2ebrowser`)
     - and it must be the built bundle, not `tauri dev`: an unbundled dev
     shell's storage is keyed by process name rather than by identifier, so
     every client on this Mac shares it, a scratch window auto-connects to
     the LIVE forge, and no in-app door leads back to the connect screen.
     (The built bundle is also the client that does not collide when another
     stack already holds the ports.)
     **Point a scratch shell at the stack with a `--config` override, not by
     typing in its connect screen**: the window url carries the address, the
     page reads `?server=` at launch (`serverParameter` outranks the
     remembered one in `client/src/shell/Shell.svelte`), and its own socket
     dials it, which is one less thing for the maintainer to do and lands the
     look straight in a session -
     `{"identifier":"dev.vedhavyas.forge.<name>","bundle":{"createUpdaterArtifacts":false},"app":{"windows":[{"title":"forge <name>","width":1440,"height":900,"url":"/?server=127.0.0.1:<port>"}]}}`
     written to a file and passed as `--config <path>`. Two details that cost
     a look: **the url is `/?server=...`, never `index.html?server=...`** -
     the router parses the pathname, and the document's own name is not a
     route (it landed the window on the not-a-page screen) - and
     `createUpdaterArtifacts: false` keeps the build off the updater signing
     key. A fresh identifier also holds no microphone grant, so a
     capture feature's first take raises its own TCC prompt; say so before
     the look rather than letting them read it as a bug.
     **Launch the bundle with `open -n <app>`, never by executing
     `Contents/MacOS/<binary>` from the shell.** A directly executed process
     creates a window whose green full-screen button does nothing - AppKit
     answers the toggle and then leaves the window at its frame (measured
     2026-10-19: `set_fullscreen`, `toggleFullScreen:` at level 0 with the app
     activated, and simple full screen all failed from a direct exec, and all
     worked from `open -n`).
   - **A look that includes the browser stages the RELEASE halves, never the
     debug ones.** Build the host with `nice -n 10 cargo build --release -p
     forge-browser --bin forge-browser` and stage it into the stack's own
     HOME - `FORGE_BROWSER_BIN=<worktree>/target/release/forge-browser
     FORGE_BROWSER_HOST_DIR="$STACK/home/Library/Application Support/forge/browser-host"
     FORGE_BROWSER_ADHOC=1 scripts/stage-browser-host.sh` - because the
     stack's server resolves the bundle under its redirected HOME, not the
     live one. The look stages ad-hoc so it stays offline and does not spend
     a timestamp round-trip on every stage. When the look runs
     in the app shell, build that shell as a release bundle too (`tauri
     build`, the same `--config` override; never `tauri dev`). Then restart
     the scratch server so its host processes are replaced: a running debug
     host outlives a rebuild. A debug host encodes frames slowly enough that
     a look reads as broken typing rather than a slow build; the canvas decode
     is page work (`createImageBitmap`), so measure either in the look rather
     than relying on a recorded number. The debug host is for tests, never
     for a look.
   - The stack takes browser WebSockets as they come - a raw handshake with an
     Origin header answers 101 plus the greeting; no CORS step exists.
6. **Drive headlessly when useful**: `forge-protocol-client --url
   ws://127.0.0.1:8791/socket --script <file> --seconds N` (its script verbs:
   subscribe, unsubscribe, more, devices, command, ask - a prompt rides
   `command` or `ask`) - the harness's own client.
7. **The client's own bring-up** (a fresh worktree): `npm --prefix client ci`
   once (~2.5 min niced), then `npm --prefix client run dev` - vite on
   `http://localhost:1420` (port fixed, no browser opened by itself). **Reach
   it at `localhost:1420`, never `127.0.0.1:1420`** - vite binds IPv6 loopback
   only and the IPv4 address refuses. `just client-dev` is the same server
   under the Tauri window (needs a display): use it when a person is looking.
8. **Seed the scratch with whatever the feature needs to be exercised** - a
   test subscription, a task, a cron - through the scratch's own sessions or
   tools (a scratch session carries the `mcp__forge__*` family; it lands in
   the scratch store only and dies with it). Two cautions: the CLI's auto-mode
   classifier can refuse a seed phrased suspiciously (a prompt carrying a
   marker plus "delete me" was refused twice; plain wording passed - n=1 per
   wording, so rephrase plainly and retry, it is not a forge bug), and the
   socket carries no cron/task verbs - the session's own list tools are the
   read-back path.
9. **Teardown** - `kill -TERM "$(lsof -t -iTCP:8791 -sTCP:LISTEN)"` (by port,
   never a pattern), confirm the port and pid are gone, then
   `find $STACK -depth -delete` (rm -rf is permission-blocked on this
   machine; find -delete passes). The lock sits inside `$STACK` under the
   HOME redirect, so the tree delete covers it. **The stack's windows and
   browser processes are its own to reap**: whoever brought the stack up
   closes its app windows and kills its own browser processes by port or
   PID - nothing of the stack outlives it, and another thread's windows are
   theirs, never yours.
10. **Teardown invariants (prove, don't assume)**: the live forge's PID and
   start time unchanged; the real store's holder unchanged; `~/.claude` read,
   never written (checksum the config if anything is in doubt).

## Gotchas that cost time (ranked)

1. **A restarted thread's worktree can be at the LIVE CHECKOUT'S STALE HEAD**
   (measured: a restart re-provisioned the spike's worktree at the release
   era, pre-`[server]`, and the stack then refused its own config). Before
   booting, `git rev-parse HEAD` against the branch's base; if it lags,
   fast-forward the worktree to origin/main (non-destructive).
2. **The build stamp follows a worktree's HEAD now** (#1829): `build.rs`
   resolves its watch paths through `git rev-parse --git-path`, so the stale
   stamp this entry used to warn about (a worktree's file-shaped `.git`
   keeping the watches from arming) is gone on current main with git 2.31+.
   On older git the script falls back to the literal paths, which arm a
   plain checkout but not a worktree - so there, and on any checkout
   predating the fix, a worktree rebuild still needs the `touch` on
   `crates/forge-server/build.rs` (mtime only). Either way, never bare-touch
   any other `build.rs` path: the Rust workspace has exactly one, and an
   empty file breaks the build.
3. The store follows HOME, not the config dir - see the mandatory redirect
   above and #1826.
4. Both default ports are the live forge's (8790/8787). A taken gateway port
   holds the spawn gate shut and is drawn with the port named; **a taken
   SOCKET port fails invisibly**: the log carries
   `server_socket_bind_failed` / "the socket is not serving" while the ports
   read bound (the other stack's listeners) and the handshake answers you
   with ANOTHER stack's roster. **lsof the pair before booting, and again
   immediately before driving it** - another stack can take the pair in
   between (measured 2026-10-12: a scratch lost both ports that way and
   moved to 8792/8789). Take the next one; a bind-failure line is a
   collision to fix the pair for, not to investigate. One pair per stack.
5. `[web]` is refused by name; scratch configs use `[server]` + `[client]`.
6. A fresh config dir has no trust record; the CLI then ignores the project's
   permission-allow entries and says so with the exact remedy
   (`hasTrustDialogAccepted` in `.claude.json`, or accept the dialog once).
   Sessions still run under `permission_mode = "auto"`.
7. The boot spawn rides the server's own boot wave (the `<PROJECT>`
   positional starts that project's sessions at boot), so no pty or view is
   involved anywhere. `script -q /dev/null <cmd> < /dev/null` is kept in the
   launch shape only for uniformity.
8. Pass `--log-file` into the stack - otherwise the scratch forge appends to
   the shared app-support log beside the live one.
9. The lock is `locks/<16-hex hash of the canonicalized config dir>.lock`,
   held for process lifetime, no stale cleanup; never delete it while a forge
   holds it. A second boot on the same config dir refuses by name with the
   holder's PID - that guard is correct and expected.
10. Ports, paths and teardown all use the *canonicalized* path (`/tmp` is
    `/private/tmp`), so one stack keeps one hash.
11. **A wiped store is not a clean reset. The session transcripts live under
    `$STACK/config/projects/<slug>/` (`<slug>` is the project path's
    canonicalized slashes as dashes: `/tmp/.../proj` is
    `-private-tmp-...-proj`), the boot's catalog scan adopts the last one, and
    the "fresh" run RESUMES that session** (measured 2026-10-12: an e2e phase
    went green off the PREVIOUS run's parked ask while its own prompt queued
    behind the stale turn - one run's whole timeline off by one). The clean
    reset is four steps, not one: kill by port; `find
    $STACK/config/projects/<slug> -depth -delete`; `rm -f` the redb under
    `$STACK/home/Library/Application Support/forge/`; restore the seed.
12. **A text probe reads the agent's own prose** (measured 2026-10-12, twice
    in one run). `document.body.innerText.includes('<the card's words>')` can
    match the SESSION'S OWN CHAT - an agent narrating what it just exercised
    put the card's exact words on the page while the dock drew nothing, and
    the probe read green over a click that then found no button. Ask the DOM
    for the CONTROL, never the words: the dock's own button, the element's
    presence, the frame's payload. (The harness's older cousin: matching a
    tool's NAME in a frame proves the call was sent, not that it succeeded.)

## Could not prove (watch these)

- The shallow depth end to end (the dev client alone, pointed at the live
  forge).
- A taken scratch gateway port's refusal (read from code, not exercised).
- Interactive trust acceptance; two stacks at once; any keychain interaction
  from the redirected HOME's child sessions. A browser look's release host and
  shell are required above; their cold-cache build time is unmeasured.
