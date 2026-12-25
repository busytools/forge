# forge client

The app that connects to a running forge and draws it. Svelte 5 on Vite,
with a thin Tauri OS host for the desktop and Android.

It is not a second forge. Every client connects to a forge someone else
started, and the socket carries everything the pages draw.

## Running it

```sh
npm install
npm run dev      # dev server on http://localhost:1420
npm run build    # dist/
npm run test     # vitest
npm run mutate   # Stryker over the modules named in stryker.conf.json
npm run typecheck
```

`1420` is fixed rather than defaulted, because the Tauri shell points its
`devUrl` at it.

A `node_modules` from before the client's own update existed fails the tests
that touch `@tauri-apps/api` at import until `npm install` refreshes it: 14
test files reference or mock it - 13 mock it, 1 of those and 3 production
files import it, and one more test only scans for the name. The update work
and the browser-host work added `@tauri-apps/api` independently; the merged
range is the browser-host's (`^2.12.0`), and the update calls now go through
`platform/tauri.ts`'s `invoke`.

`just client-dev` runs the app itself in development: the window over that
dev server, reloading on a frontend edit, with nothing installed and no
bundle built.

## The shell

Two layers are called the shell and they are not interchangeable. **The
Svelte app shell** is `client/src/shell/Shell.svelte`, the page root on
every client: it owns the page's one socket connection, the route, and the
top-line strips drawn over the pages - the protocol-skew line, a settings
frame that could not be read, and the stale or quiet connection line -
handing pages that connection; a drawn session page takes the line into its
rail footer. **The Tauri shell** (`src-tauri/`) is the thin Tauri 2 OS host
around the page: the page holds the socket on every client and shares one
TypeScript core, with the capabilities that differ by client behind the
no-defaults `Platform` seam (`src/platform/index.ts`, `src/platform/web.ts`
in a browser, `src/platform/tauri.ts` in the Tauri shell): the seam's 32
members - including `shellBrowserChords()` and a `setBrowserKeyboard()`
returning a Promise - are all required and both clients implement each
explicitly, with no base implementation and no default method; a source
sweep (`src/platform-boundary.test.ts`) forbids `@tauri-apps`,
`__TAURI_INTERNALS__`, `isTauri` and `canHost(` in non-test `.ts` and
`.svelte` sources under `src/` outside `src/platform/` (test files are
skipped). The Tauri shell carries the native picker and save dialog,
notifications, share intake, microphone capture, clipboard, biometrics,
updates and the perf sink, and on macOS the local key monitor for the browser
takeover's chords; it holds none of the socket, the records or the browser
viewer and canvas. The crate is its own cargo workspace
root, so the repo's cargo gates and CI's other cargo jobs do not reach it:
CI's `client-tauri` (Linux) and `client-tauri-macos` (macOS) jobs run its
clippy and tests, and the `cargo fmt --check` job runs the rustfmt check
against its manifest. They run when the shell, `crates/forge-capture`,
`clippy.toml`, the root `Cargo.toml` or the toolchain changes, and on the
gate's files (`justfile`, `ci.yml`, `.github/actions`); the macOS job also
runs on browser-graph paths and `scripts/` changes. The ruleset requires two
checks: `ci-required`, which
fails if a job whose paths changed was skipped, and the docs workflow's
`build site`. `just check`
reaches it through
`client-tauri-fmt` (the shell's own `cargo fmt --check`, which `just fmt`
runs too), `client-tauri-clippy` and `client-tauri-test` (the crate's own
clippy and nextest run) and `client-android-warnings` (the crate compiled for
`aarch64-linux-android` with warnings denied), and the Unicode punctuation
gate and the client's Prettier step do too.

```sh
npm run tauri dev     # dev server plus the app window
npm run tauri build   # forge.app and a dmg, under src-tauri/target/release/bundle
```

Which build needs `dist/` is worth knowing. A bare `cargo build` does not,
because it never resolves `frontendDist` at all. The CLI build does, and
runs `npm run build` first to produce it. The dev window loads the dev
server instead and needs none.

The recipes differ by what they cover. `just client-tauri-clippy` and
`just client-tauri-test` are the crate's lints and its tests alone.
`just client-tauri-check` is the routine gate before handing a change here
over: it compiles the shipping configuration first, with `--locked` (which
catches a manifest edit rewriting the tracked `Cargo.lock`), then runs those
tests; the build resolves `dist/` and validates the identifier, without
producing a bundle, so it is quiet. `just client-tauri-bundle` adds `forge.app` and the dmg,
and is the only one that produces the dmg. It is also the only one that
opens a Finder window, because the dmg step mounts the image and lays the
mounted volume out with AppleScript. `just client-release` builds the app bundle alone
and installs it over `/Applications/forge.app`; it is the client half of
`just release`, and `--bundles app` is what keeps the dmg step out of it.

Two traps sit between a hand-typed command and a working one, and the
recipes here carry the working form. The CLI reads `CI` from the environment
as its own boolean `--ci` flag, so a `CI` holding anything but `true` or
`false` - `0` is what forge's sessions set - stops the build before it
starts; passing `--ci` explicitly overrides it. And `npm` swallows a bare
`--`, so a cargo flag has to arrive as `run tauri -- build -- <flags>`.

## The browser

**The client is a viewer.** The browser a session's `browser_*` tools drive
belongs to the SERVER - its CEF host, its Playwright driver and its profiles
all live there (`crates/forge-browser`, staged by `scripts/install.sh`) - and
this app carries no engine, no driver and no profile. A surface attaches to
a profile over the socket, receives the frames the server relays, and sends
the person's gestures back.

`src-tauri/src/browser/` is gone: the page owns the browser viewer on every
client, and three things about it are worth knowing before changing them:

- **One canvas viewer on every client.** `src/browser/BrowserSurface.svelte`
  paints each WebP frame the server relays on a canvas and sends the
  person's gestures back over the page socket. `src/browser/link.ts` is the
  one seam, with `src/browser/wire.ts` as its one implementation, so the
  surface, the strip and the dock never ask which platform they are on. The
  file picker and the download save go through the `Platform` seam: a
  browser answers them with its own page prompt and Blob save, while the
  shell's native dialog and save window are thin commands
  (`client_pick_files`, `client_save_download`).
- **Exactly one viewer controls the browser.** A surface attaches as a
  watcher; the bar's **take control** sends `browser_control`, the server
  moves the role, and only the holder's input reaches the page. The server
  pushes who holds it (with this connection's own viewer id), so the bar
  draws take or release from the server's truth rather than a guess.
- **The browser's profile is the org's, and each tab belongs to the session
  that opened it.** No tool names a profile: `forge.toml` resolves the org's
  (or a project's override), and a session's calls land on its own tab. A
  hand-off names the tab to show, so the person sees exactly the page the
  agent meant; the bar's page label names the one page the surface shows
  (never a list of the profile's tabs), and a popup opened by the page follows
  the surface in while the takeover is up.

`src/socket.ts` is the one transport's frame reader on every client;
`src/browser/host.ts` is the browser's wire narrowing and its pure tab-row
helpers, and `src/browser/wire.ts` drives the server's browser over the page
socket's own messages (`browser_view`, `browser_tabs`, the input and resize
frames).

A start has no terminal to report to, so it writes to
`~/Library/Logs/dev.vedhavyas.forge/forge.log` instead. That file is
named after the product rather than the crate, and it is appended to
rather than rewritten, so read the last line: `forge client started`
means it reached the window, and `failed to start` means it did not and
carries the reason. A start that fails before the logger exists writes
that line itself, because nothing else would.

The page's frame cost goes to
`~/Library/Logs/<identifier>/forge-perf.log` (`<identifier>` the shell's
bundle identifier - `dev.vedhavyas.forge` for the installed app). **A page
with no shell sends the same records over its socket** and the server writes
them to `forge-perf-web.log` beside its own `forge.log` (under the
machine-local forge `logs/` directory), with one rolled copy - a batch posted
while the socket is down is dropped rather than queued, because a log is a
diagnostic and an outage backlog is not the frame cost. Either file holds one
JSON line per record: `run_started` when a page attaches, `summary` every
ten seconds (frames, how many were slow, the worst gap, and `hidden` when
its window crossed a period the page was not watched), and a `frame` line
for each frame at or over 50 ms with the surface and seat it happened
on, plus `longtask` lines naming the work that blocked. **The frame loop
runs only while the page is being watched** - visible and with focus, its
boot reading included: a hidden window, or a window without focus,
schedules no next frame, so a client nobody can see stops waking the
display 60 times a second. Losing focus to another app or the menu bar
stops it too, on purpose: the cadence is measured for what the person is
looking at. A phone's resume arms it from the shell's
`client://foreground`, because Android reports neither focus nor reliably
a visibility change on return. The first frame after the page returns
carries the whole away period, and its `hidden` names it a gate rather
than a freeze, the same way a hidden window's gap is named. A `tick` line
records a session page's 30 s clock write when the span to the next frame
is 50 ms or more, with the seat, the surface, that span and `hidden`,
saying whether the span crossed a period the page could not be watched or
a period the window was not focused; the span is an upper
bound, because the wait for the frame is on it and so is anything else
that wrote in the window. Only a tick that follows an alive frame (within
250 ms) is written, since a write inside a dead frame period is not its
cost, and only the session page calls `noteClockTick`. A slow frame also
carries the Web Worker heartbeat: `worker_beats` (the worker's
one-a-second ticks that reached the page across the gap),
`worker_max_late_ms` (the WORST lateness among them, omitted when no beat
landed - a blocked main thread queues the ticks and delivers them in one
burst), `worker_since_beat_ms` (how long before the frame the last tick
arrived, absent until the first tick: that first arrival calibrates the
clocks and reports a lateness of zero), `worker_expected_beats` (how many
ticks the gap was due at `worker_tick_ms`), and `worker_tick_ms` itself.
**Read the count AND the lateness - both axes decide:**
`worker_beats` about equal to `worker_expected_beats` with a LOW
`worker_max_late_ms` is a page that ran on its usual clock while frames
stopped (a compositing or visibility gate, not a busy thread); the same
count with the worst lateness APPROACHING the gap is the busy-main-thread
burst, the ticks queued and delivered on release; about one beat against
a far larger expected count is the suspended shape (a resumed page fires
its one overdue interval); zero against at least one expected means
nothing ticked. A slow frame's record is written one macrotask after the
gap, so the ticks queued during a blocked gap - which the browser
delivers after the frame callback that measured it - are on the record
rather than reading as a page that stopped. A worker that fails to load
writes one `heartbeat` record with `heartbeat: false` (its `name`
carrying the event's own error, or the event's type where a plain Event
has no error) and no beat fields from then on; a page with no Web Worker
says `heartbeat: false` on its run line, so absence never reads as zero;
a run line saying `heartbeat: true` with no beat field ever appearing is
a worker that loaded but never ticked. **Measured in headless Chromium
155:** a 2,500 ms block produced a record with a 2,999 ms gap, 3 beats,
worst lateness 2,452 ms and 2 expected - the burst on the record, under
both axes above; and in a page whose frames and own timers the engine had
throttled, the worker kept its one-second cadence. That engine runs no
rAF headless, so those captures drove the frame loop on a timer, and the
ordering claim (block, queued messages, deferred record) is scoped to
that measured engine - Chromium's task queues - not asserted for WebKit.
**The packaged app is not exercised by any of this:** the captures ran a
standalone page with the probe's logic copied, and the Tauri/WKWebView
path - where the log actually lives - has no reproducer here; running
the packaged window is what the read-only rig rule forbids for this
watch. The custom-scheme worker-load question
(tauri-apps/tauri#9975) is exactly what a `heartbeat: false` record will
answer from the live log after the next release. **Not measured:** the
tick rate in an occluded or locked WKWebView (this repo measured frames
stopping there, not a worker's timer), so a silent heartbeat there is read
against `worker_since_beat_ms` and the display state rather than assumed
to be a stopped page. A seat's open
writes its own records beside those: `switch` when its conversation
opens (the column taking the seat on - a click, a deep link, a reload, a
reconnect), `drawn` when the seat's terminal state is on screen, carrying
which state it was - `conversation` or `empty` is the seat's own answer;
`waking` (the waking line and the not-running line) or `refused` is the
column saying something else - `painted` when the first row the browser
gave a box is on screen, and `quiet` when the frame loop is back to
a normal cadence. An open can carry two drawings: a placeholder
(`waking`/`refused`) does not end it, and the content's own drawing
follows with the total time since the switch; only a
`conversation`/`empty` drawing is followed by `quiet`, and never one
between a placeholder and the content. **`painted` is the pixels where
`drawn` is the model**: the drawn mark is written on the flush that first
holds the seat's turns, before that flush's own DOM exists, so it cannot
say when a reader first had a row to look at - an open that drew at 80 ms
and painted at 10 s is two different stories, and only this record tells
them apart. It is written once per open, by the first row that is not a
held row and whose measured height is above zero - a held row keeps its
wrapper mounted and reserves a height while it draws nothing - and dropped
with the seat that opened; an open the seat answers `empty` drops it too,
so the first message that arrives minutes later is not stamped with the
whole wait. `ms` covers the open as a whole, including any period the
window was hidden or occluded: the mark waits for a measured row, and
neither this record nor `drawn` carries a hidden flag. The drawn, painted
and quiet records carry the time since the switch, and `quiet` carries
`hidden` when its span crossed a period the page was not watched. Slow frames are what the file is for; a
quiet log is a client that is keeping up.

**A switch's client-side gap has marks of its own (#2513).** `click` is
written at the page's delegated click handler (`Shell.svelte`), before the
route moves, and carries the seat. `subscribe` is written where the frame
leaves this side - after the socket write in `socket.ts`, for every client -
with `declare`, `since_click_ms` on the first subscribe a click causes, and
`auto`: `auto` is true when no click or conversation opening happened after
the last snapshot completed, which is the repeated re-subscribe shape.
`snapshot` carries the frame's JSON length in string units (`chars`) and its
parse time (`parse_ms`), measured at the page's own boundary, plus `via`
and `frame_kind`. A `connection` record, written once a second while
anything happened, carries `subscribes` and `snapshot_chars` with
`subscribe_rate` and `snapshot_chars_per_s` - the pair that tells a switch's
own subscribe apart from a client re-subscribing back to back. **The browser
takeover's own round trip has marks (#2645):** `input` where a gesture leaves
and `paint` for the first frame after it, with the frame's `seq`; `input`
names the gesture (`mouse:press`, `mouse:release`, `key`, `text`, `wheel`; a
pointer move is a stream and is not marked). Both carry `surface: "browser"`,
the profile and the tab, so one gesture pairs with the frame that answered
it. **One writer per client**: the page marks on every client, since
`BrowserSurface.svelte` paints the canvas and sends the gesture on every
client. `input` is written after the socket accepted the gesture and `paint`
follows `drawImage`, so the round trip includes the main-thread dispatch. All
clients run the page's probe: the desktop's records go through the shell's
`client_perf` command to `forge-perf.log`, and the web page's records are the
same shape, written by the server to its own `forge-perf-web.log`.

## Notifications

An ask raised on a seat the person is not looking at becomes one OS
notification: a question, a permission, a Slack draft, a browser, terminal or
document hand-off, a settings write or a vault call, read from the home
roster's per-seat pending state and fired on the transition into it, once per
ask. The seat on screen is not announced while
the page has focus, and answering an ask clears its mark so the next one on
that seat is news again. A decision wait on the board notifies once per raise,
with no focus exemption. The page runs the rule on every client
(`src/notify.ts`) and hands the notice to `platform.notify`.

The Tauri shell delivers per platform (`src-tauri/src/notify.rs`). On macOS
`src-tauri/src/notify/macos.rs` posts through `NSUserNotificationCenter` with
a delegate installed before the app runs, remembers each notification's
target (the seat, or the project's board for a decision wait) under its
identifier, presents a wait even while the app is focused, and routes a click
(whether the app was already running or launched by that click) once the
page's `client://notification` listener has acknowledged it is attached
(`client_notifications_ready`); a cold launch answers `client_tap_seat` from
the same remembered target. On Android the shell delivers through
`tauri-plugin-notification`: the notification carries the seat, a click brings
the window forward and the page opens that seat (or the board, for a decision
wait), and a cold launch asks `client_tap_seat` for the remembered target.
**Android needs both the `POST_NOTIFICATIONS` permission and the
`asks` channel**, and both are registered at startup; the Tauri host holds a
notice while Android cannot show a permission prompt and asks when the person
is back in the app. A browser page delivers through its own `Notification`
API: it queues what would fire until the next pointer or key gesture and asks
for permission then, because browsers refuse a request made without user
activation, and it respects a refusal silently and never asks again.

The icon is the `panes` mark from `src/brand.ts`, on the `--bg` ground in
the `--accent` colour. Render the mark to a 1024 PNG and pass that to
`npx tauri icon` - the `icons/icon.png` the generator writes is a 512 and
will not reproduce the `.icns` on its own, so it is not committed. The
five files `bundle.icon` names are, and the first `.png` in that list is
the one the codegen embeds, so deleting `icons/32x32.png` is a hard
compile failure rather than a smaller bundle.

The version is this crate's own rather than the workspace's: it sits in this
crate's `Cargo.toml`, because the shell is its own workspace root and the
workspace bump cannot reach it. `just release` bumps it to the release
version, so the tag and the installed app carry the same number.

## The client's own update

The desktop shell checks for a newer release once at launch: one request to
`releases/latest/download/latest.json` on `busytools/forge`, from the
`plugins.updater` block in `tauri.conf.json`. The home header draws an
`↑ v1.0.116 available` notice beside the `client` build pair when there is
one; clicking downloads and
installs it, and the line then offers the restart that finishes the swap.
Nothing restarts on its own. A browser page served beside the manifest draws
`latest vX` as text when a newer release is published; the next load carries
it, because there is no shell to update.

The bundles are signed with a minisign keypair of their own, separate from
the app's codesign and from the Android release keystore:

```sh
mkdir -p ~/.tauri && chmod 700 ~/.tauri
npm run tauri -- signer generate -w ~/.tauri/forge-updater.key
```

The public half is inlined in `tauri.conf.json` (`plugins.updater.pubkey`).
The private key and its password live only under `~/.tauri/` - never in the
repo - and the release recipes read them through
`~/.tauri/forge-updater.properties` (`keyFile`, `keyPassword`).

**Back all three files up.** Losing the private key or its password means no
future release can be signed for the desktops that exist: every installed
client would need a manual reinstall onto a new key. The same discipline the
release keystore carries, for the same reason.

`bundle.createUpdaterArtifacts` makes the app bundle target emit
`forge.app.tar.gz` and its `.sig` beside it. Tauri creates that pair during
the build, before the profile is embedded and the app signed again, so
`client-release` regenerates the tarball from the re-signed bundle and signs
it with the updater key, replacing the build's pair. The release recipes fail
rather than skip when the key is missing, the way the Android half fails on
its keystore, because a release that publishes no signed tarball is a release
no client can update from. And `client-release` reads the built pair back
before swapping anything in: the CLI signs with whatever key the environment
names and only warns when that is not the pinned one, so
`scripts/check_updater_signature.py` compares the signature's key id with
`tauri.conf.json`'s pubkey and the signed version with the release's, and
checks that the tarball carries the app's embedded profile and keychain pair,
the way `client-android-release` reads the APK's signer back.

### The keychain profile

The app's keychain entitlements - `com.apple.application-identifier` and
`keychain-access-groups` - are only honoured when a Developer ID provisioning
profile carrying the same team and application identifier is embedded in the
bundle. The profile is a separate artifact from the codesign identity and the
updater key, and it lives outside the repo beside them:

```sh
~/.tauri/forge.provisionprofile
```

Mint it once in the Developer portal: Certificates, Identifiers & Profiles ->
Profiles -> + -> Developer ID, pick the `dev.vedhavyas.forge` app id and the
Developer ID Application certificate, and download it. The profile carries the
team's keychain wildcard (`KALKD5L7NF.*`), which authorizes the literal group
the app's entitlements name. It also pins the Developer ID Application
certificate it was minted with, so it must be re-minted when that certificate
renews (the current one renews on 2027-12-22; the profile itself runs to
2044). `check_client_entitlements.py` refuses a profile whose
`DeveloperCertificates` does not carry the certificate the app is signed
with.

`client-release` reads `FORGE_PROVISION_PROFILE`, else
`~/.tauri/forge.provisionprofile`. When a Developer ID identity is present it
fails rather than skip if the profile is missing, the way the updater key and
the Android keystore do. After the build it embeds the profile at
`Contents/embedded.provisionprofile`, signs the app again with
`client/src-tauri/entitlements.plist` and a secure timestamp, and reads the
signature back.

A release publishes five assets: `forge.app.tar.gz` and its `.sig`, the arm64
APK, the web archive, and `latest.json` - the manifest all three halves read.
The tarball is regenerated from the re-signed bundle after the profile is
embedded and the ticket stapled, so the desktop updater installs the app that
carries the profile and the keychain pair, not the build's pre-embed one.
`scripts/update_manifest.py` writes the manifest with the `.sig`'s content
(only its trailing newline trimmed, because the plugin base64-decodes the
value whole), the web archive's sha256, and the release URLs; the `android`
and `web` blocks sit at the top level rather than inside `platforms`, because
every `platforms` entry must carry both a `url` and a `signature` or the
whole file fails to parse. `just publish <version>` creates the release for a
tag already on origin, and `just release` runs it itself as its last step.

The phone reads the same manifest. Its top-level `version` is what the app
compares against its own, and the `android` block beside `platforms` carries
the APK's `url` and the release page's `release` (the desktop parser ignores
those keys). The phone installs nothing itself: the header's line opens the
release page in the browser, and the APK is installed by hand from there,
which is why the app declares no install-packages permission. The Android
side is `app/src/main/java/dev/vedhavyas/forge/UpdatePlugin.kt`, project
source that `tauri android init` would regenerate away - re-apply it the way
the section below describes.

### Notarisation

A Developer ID build is notarised before it ships. Tauri's own notarisation
pass runs inside the build, before `client-release` embeds the profile and
signs again, so its ticket names a signature the recipe replaces. The build
therefore runs with `--skip-stapling`, and `scripts/notarize_client.sh`
notarises the final bundle after the re-sign: it zips the app, submits it with
`notarytool submit --wait`, staples the accepted ticket, and reads the result
back with `stapler validate` and `spctl`. The updater tarball is packed after
the staple, so an auto-update installs an app that carries it. The script
fails rather than skips at every step: a rejected submission prints its id
and, when the log can be fetched, Apple's log, and a failed staple or a
Gatekeeper rejection stops the release before the swap.

The secret half of the credential lives outside the repo, beside the updater
key and the profile:

```sh
~/.tauri/forge-notary.properties
```

It holds the App Store Connect Apple ID, an app-specific password minted at
appleid.apple.com (Sign-In and Security -> App-Specific Passwords, not the
account password), and the team id, one per line:

```
APPLE_ID=you@example.com
APPLE_PASSWORD=xxxx-xxxx-xxxx-xxxx
APPLE_TEAM_ID=KALKD5L7NF
```

The team id is not secret; only the Apple ID and the password stay out of the
repo. Environment variables of the same names win over the file, and
`FORGE_NOTARY_PROPERTIES` names a different file. The team id may be left out:
the pre-build check reads it from the provisioning profile's
`TeamIdentifier`, and the notarising run reads it from the signature the app
was signed with. `client-release` refuses to build a Developer ID client when
the credential is missing, the way it refuses without the profile or the
updater key.

The script passes the app-specific password to `notarytool` as an argument,
so it is visible in `ps` to anyone running as this user while a submission is
in flight. Apple's `notarytool store-credentials` with `--keychain-profile`
avoids that at the cost of a second place the credential lives; this recipe
keeps the environment and file route.

## The web image

The same build, served to browsers: a client-only image under `client/docker/`
that carries the built `dist/` and serves it from a volume. There is no server
half in it - a page connects to a forge somewhere else.

```sh
npm --prefix client run build
docker build -f client/docker/Dockerfile -t forge-web client
docker run -p 8080:8080 -v forge-web:/srv/forge-web forge-web
```

`localhost` origins connect as they are, so the command above needs no
config. A page served from any other host needs that page's own origin in
the forge's `[server] allowed_origins`, whatever address the forge itself is
reached at.

The image ships with the build inside it, so an empty volume is seeded on
first start. A small poller then keeps the volume at the published release:
it reads the same `latest.json` every other half reads, takes the `web`
block's version, url and sha256, verifies the archive before extracting it,
and flips a `current` symlink - an update lands on the next request and
nothing ever restarts. A failed poll is not fatal; the container keeps
serving what it has. The manifest is written beside the app, and the page
reads it same-origin to draw which build it is serving and what is published.

`Cache-Control: no-cache` plus an ETag is a rule, not a default: a swapped
build must not hide behind a cache. It is pinned in `docker/nginx.conf` and
in `docker/test_serving.sh`, which runs against the built image;
`docker/test_poller.sh` pins the poller's swap, its same-version skip and its
refusal of an archive that does not match the manifest's sha256.

The image is published to `ghcr.io/busytools/forge-web` on a release tag,
under `v<version>` and a moving `latest`. The org's packages start private
and a workflow token cannot change that, so the first publish needs one
manual step before an unauthenticated pull works: the package's settings
(Package settings -> Change visibility) set to public.

One poller per volume: two would fight over the same symlink and staging
directory, and the one-container contract is the shape this ships in.

## The Android target

The same shell builds for Android through Tauri's own CLI. It wants the
Android SDK with an NDK, and a JDK 17 or newer, and the raw command below
reads `ANDROID_HOME` or `ANDROID_SDK_ROOT`, `NDK_HOME` and `JAVA_HOME`:

```sh
export ANDROID_HOME=/path/to/sdk     # a root with cmdline-tools in it
export NDK_HOME="$ANDROID_HOME/ndk/<version>"
export JAVA_HOME=/path/to/jdk
```

`just client-android-release` resolves those itself rather than requiring
them, because a fresh shell may export none of the three while the CLI's own
fallback lands on an empty `~/Library/Android/sdk` first: it takes an SDK
that holds `platforms/` or an `ndk/`, the NDK inside it, and java from
`PATH`, prints what it found, and fails with this section's name when it
genuinely cannot.

`src-tauri/gen/android/` is the Gradle project `tauri android init`
generates, and it is committed: the manifest, the Kotlin activity and the
Gradle files are project source rather than build output, so its local
edits - the manifest's mic and notification permissions and its removal of
the notification plugin's reboot receivers, the
activity's back handling and the window insets it hands the page, the
update plugin (`app/src/main/java/dev/vedhavyas/forge/UpdatePlugin.kt`) and
the release signing block in `app/build.gradle.kts` - survive a clean clone.
**The phone carries no browser**: it is a viewer of the server's, and its
page paints the frames on a canvas (the APK check in `just
client-android-release` refuses one carrying a driver tree or a libnode).
Re-running `tauri android init` overwrites the generated files, so re-apply
the edits after one. The debug APK is one command, and it builds the
frontend first the same way the desktop build does:

```sh
npm run tauri -- android build --debug --apk --ci --target aarch64
```

It lands at
`src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk`,
signed with the debug keystore under `~/.android/`, and side-loads onto a
phone. The debug keystore and `rustup target add aarch64-linux-android` are
the prerequisites; a device is arm64.

The manifest declares `RECORD_AUDIO` and `MODIFY_AUDIO_SETTINGS`: wry's
`WebChromeClient` requests both together for a `getUserMedia` prompt, so one
missing from the manifest denies the whole request. It also declares
`POST_NOTIFICATIONS`, which API 33+ needs before the `asks` channel can
deliver anything.

### The release APK

`just release <version>` stages a release-signed APK at
`src-tauri/target/release/bundle/android/forge-<version>-arm64.apk`, and
`just client-android-release <version>` runs that half alone; the release's
publish step attaches the file. Release builds sign
with a keystore at `~/.android/forge-release.keystore`, minted once:

```sh
keytool -genkeypair -v -keystore ~/.android/forge-release.keystore \
  -alias forge -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=forge release"
chmod 600 ~/.android/forge-release.keystore
```

and named in `src-tauri/gen/android/app/key.properties`, which is gitignored
like the keystore itself; neither is ever committed:

```properties
storeFile=/Users/you/.android/forge-release.keystore
storePassword=<the password you chose>
keyAlias=forge
keyPassword=<the same password>
```

`storeFile` must be an absolute path: a relative one resolves inside the
checkout. The keystore itself (and any `*.jks`) is gitignored at any depth
under `gen/android/`.

The recipe refuses before building when either file is missing, and reads
the version, the ABI and the signer back off the built APK afterwards. Keep
both files backed up: the keystore is the app's identity, and every future
release must be signed by it to upgrade in place. One one-time note: the
first release-signed install needs the debug-signed build uninstalled from
the phone first, since Android cannot replace an app across signatures.

## What is here

- `src/wire/` - the server's shapes, typed against the fixtures under
  `src/dev/` and pinned to the server's own copies by `salvage.test.ts`.
  `src/wire/README.md` carries the provenance and every re-sync since. The
  pages type their props against these, so the two halves cannot disagree
  about what a home looks like.
- `src/components/` - the pieces every page draws with: the row, the band
  card, the lifecycle mark, the brand mark, the icon sprite. One theme, one
  copy of each.

**The sprite is inlined by the Svelte app shell on every page, and every icon
a page draws is a `<use>` reference to it.** `Sprite.svelte` inlines it once per
page and rows and pages draw through `Icon.svelte`, which is what lets a
page's own rule colour an icon by the row it sits in. The set is Lucide's
(MIT) with one exception: the Slack brand mark ships beside it, because a
logo is the one glyph Lucide deliberately does not carry. `Sprite.test.ts`
holds the sprite to what the session and composer drawings ask for, so an
icon a page draws and the sprite lacks fails the suite rather than drawing
as a gap.

- `src/theme.ts` - the palettes and typeface stacks the names resolve to.
  The greeting carries the NAMES; the values live here, and there is no
  client-side reader of `forge.toml` by any path.
- `src/assets/` - `web.css` and `sprite.svg`, salvaged from the retired
  web-view crate before its deletion. The fonts live in `public/fonts/`.

`forge.toml` is the server's, and the client never reads it: `[client] mark`,
`[client] theme` and `[client] font` arrive in the greeting. `ClientSettings`
carries a name for each, not a value.

## Every cell the server's home draws

Three of the four reads this file used to list as missing now cross on the
home's snapshot and the home draws them: `work` fills the fleet row's tree
cell, `would_bind` decides the second of the two start refusals (no model
declared comes first, then no usable accounts), and
`forge_version_short` carries the header's version. `tasks` moved to the
`board` subject, where the board draws them, and the home's fleet read
carries each project's task count. The fixture's `projects[]` entries are
`{project, work, would_bind, chip}` - four fields; the board's fixture
carries the rows and crons. `chip` still rides `ProjectWire` though the
home does not draw it; `crons` does not ride the home at all. The retired
web-view crate's `home.rs` was the port's source for the markup.

**The unseen marks cross too**, as `unseen` - a list of slots. The server's
`Live` owns that fact and a client cannot reconstruct it from the records,
so it is carried rather than derived, and the client draws the state when
it is handed one.

## The status the snapshot carries, and the frames that draw it

`service_status` crosses on the home subject. It draws live and from the
snapshot: the report is a keyless frame that rides every connection, so
each open conversation draws it as it arrives, and the home's held report
draws above the band - the read a page attaching late finds, because the
core's statuspage probe fires once, before a client attaches. A forge that
failed at startup
draws nothing anywhere - no client ever reached its socket, and the
connect screen is all there is.

Two things the home does not draw are the schedules a project holds and
the account that a project row's chip names. Each is drawn elsewhere: the
schedules row on the session page's strip keeps the seat's own set, read
from the `board` subject since #2517; the account sits on the session
page's rail footer, beside what it is costing. Neither is a gap in this
page.

## Where a cold load lands

The app opens on the address it last connected to, which it keeps in the
webview's own store. `src/connect/remembered.ts` is the store,
`src/connect/boot.ts` is the launch: read the address, try it, and land on
the home when something answers. When nothing does, or when there is nothing
remembered, the door comes back carrying the address that was tried and the
reason it did not answer.

A launch with nothing to open on rewrites `/` to `/connect`, which is the
door's own URL, so a reload lands in the same place. What is kept is the
address that last WORKED - a failed one is not forgotten, since that is the
one a person is about to fix, and retrying it is what the next launch is for.

**The connection is booted on any route; the ROUTE moves only from the
root.** A deep link is how a seat stays reachable and `/fixture` draws
without a server, so both keep the page they were addressed at and take the
socket that page reads. Only `/` lands on the home or the door, because it is
the one URL that names no page of its own.

`/connect` is where a failed launch is easiest to see: the door is already on
screen when the attempt lands, so the reason arrives on it after the fact
rather than opening it. That is why the door follows the Svelte app shell's
failure instead of seeding it once.
