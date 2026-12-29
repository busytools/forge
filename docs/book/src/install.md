# Install and build

## Prerequisites

- **Rust nightly, at the pinned date.** `rust-toolchain.toml` pins an
  exact nightly channel plus the `rustfmt`, `clippy` and `rust-src`
  components. With `rustup` installed, the pin is applied
  automatically the first time you run a cargo command inside the
  repository, so there is nothing to select by hand.
- **The `claude` CLI, for the `cli` engine and the opt-in engine parity
  matrix.** The built-in `forge` engine and the usage probe need nothing
  from it: the provider User-Agent is forge's own version. forge does not
  bundle the CLI or talk to the Anthropic API on its own. `just engine-parity`
  and the opt-in `real_claude` SDK tests compare against the CLI and need it
  too. See [The engine](./configuration.md#the-engine) for the two values.
- **The `claude-headless` binary.** That is the built-in engine's binary: a
  session whose config resolves no other engine spawns the certified port
  instead of the `claude` CLI, so the binary must be on `PATH`: copy the
  certified artifact into any directory on `PATH` **under the exact name
  `claude-headless`** and `chmod +x` it. The artifact is not publicly
  distributed and forge does not ship it: it comes from the private port
  repository's certification record, which names the certified build's
  commit (`404493f2` at the time of writing). A reader without access to
  that record sets `engine = "cli"` on every org and on every project the
  org names, adding the key where one is absent - an absent key falls to
  the enclosing level's engine, and with no key set at any level resolves
  the built-in `forge`, which also needs the port - until they have the
  certified port; a stored thread row that records `forge` outranks those
  keys, so resume that thread through `agents__spawn` with `resume_session`
  and the `engine` argument `cli` (a resume that states an engine revises
  the row); if that resume is refused because the session has no transcript,
  the refusal names the fresh route: spawn it fresh with `agents__spawn` under
  the same label without `resume_session`, restating the `engine` argument
  (`cli` here) and any `cwd` the spawn used - or despawn it. Never install the port as
  `claude`:
  that name is the `cli` engine's binary, and taking it over leaves every
  CLI session running the port. It takes the same arguments, stdin and
  environment as `claude -p`, and needs no config or side file; forge never
  runs `--version` on it. Without it, a spawn on the built-in
  engine - or on an `engine` key or `agents__spawn` argument that names
  `forge` - fails with an error naming the binary and what chose it rather
  than falling back to `claude`; a session whose resolved engine is `cli`
  runs without it. The build must also speak forge's `hostTools` and
  `host_tool_call` seam: `engine = "forge"` (the default) declares its
  host-native tool catalogue to the engine over it, and an older
  `claude-headless` ignores the field, so the session runs without forge's
  host tools. forge logs a warning and posts a session notice naming the
  missing surface; update the engine binary to a build that speaks the
  seam, and update `claude-headless` before upgrading forge. Roll
  `claude-headless` and forge back together: a reverted forge against the
  newer engine has no working tool surface, so restore the previous engine
  binary or set `engine = "cli"` and expect no forge host tools.
- **`cargo-nextest`**, for the test suite. `just check` uses it rather
  than `cargo test`.
- **`mdbook`**, for the book. CI pins `0.5.4`; rule 11's workflow
  verifies a UI change with `mdbook serve docs/book`.
- **`just`**, if you want the task recipes. Most wrap a cargo
  invocation you can also type out.
- **Node and npm, for the client.** `just check` runs the client's
  Prettier, ESLint, `svelte-check`, `tsc` and vitest steps, and its
  android warnings check (`client-android-warnings`, the shell crate
  compiled for `aarch64-linux-android`), and
  `just client-tauri-check` builds the shell in its shipping configuration;
  `just release` builds and installs it. CI uses Node 24, and
  `npm --prefix client ci` fetches the client's dependencies. The client
  also builds for Android, which additionally wants the Android SDK, its
  NDK and a JDK 17 or newer; the recipe is in `client/README.md`.
- **A C and C++ toolchain, `cmake`, and `libclang`.** `forge-workspace`
  depends on `forge-dictate`, which builds two native model runtimes
  (`transcribe-cpp-sys`, `llama-cpp-sys-2`), and on `forge-tts`, whose
  Kokoro engine compiles bundled espeak-ng through CMake - so these are
  needed to build the binary at all, not only to run `--workspace`. `cmake`
  and a C compiler were already required before that, through `aws-lc-sys`;
  the C++ compiler and `libclang` (for `bindgen`) are what the speech
  runtimes add.

  On macOS: Xcode Command Line Tools cover the compilers and
  `libclang`, and `cmake` comes from Homebrew. On Debian and Ubuntu:
  `build-essential cmake libclang-dev`.
- **ALSA headers, on Linux only.** `cpal`'s Linux backend links against
  ALSA. On Debian and Ubuntu that is `libasound2-dev`; macOS needs no
  audio package.

### About the nightly pin

The pin exists so every developer and CI build use the same compiler,
and CI enforces it rather than trusting it: the toolchain action reads
the channel out of `rust-toolchain.toml`, installs it, and then asserts
that the toolchain rustup will actually select matches the pin. That
guards against a `RUSTUP_TOOLCHAIN` in the environment or a rustup
override on the runner quietly moving CI to a different compiler while
the file still reads as authoritative.

Bump it deliberately, in its own change. No crate in the workspace
opts into an unstable language feature with `#![feature(...)]`, so the
pin buys reproducibility rather than access to any particular nightly
feature. The published rustdoc is the one exception: it needs
`-Z unstable-options --enable-index-page`, which is nightly-only.

## Development is macOS-first

forge is developed and run on macOS. Other platforms compile, and CI
builds and tests on Linux - with two jobs on macOS. One runs the
workspace clippy there, so the `cfg(target_os = "macos")` arms the Linux
clippy job compiles out are still linted; `just check` runs that same
clippy on whatever platform you run it on, so a macOS checkout lints them
locally too. The other compiles the server's browser host and the shell's
macOS pieces, runs the host's own tests and the shell's clippy and test
steps, and covers the install and FSEvents checks no Linux runner can run
- but one thing behaves differently:

- **App-level chords use Cmd on macOS, Ctrl elsewhere.** The pane
  toggles (`Cmd+Left`/`Cmd+Right` vs `Ctrl+Left`/`Ctrl+Right`) and
  toggle-all-tool-calls (`Cmd+X` vs `Ctrl+X`) swap their modifier.

## Build and check

```bash
just check
```

That runs four independent groups concurrently: the fast checks
(`cargo fmt --check`, the Unicode punctuation gate, the
orchestrator/thread rename sweep `rename-sweep` with its planted-word
control, the book's client-page word-count gate, the scripts' own tests,
`script-tests`: the release
manifest's, the client-dependency bootstrap's, the client-quit script's,
the main-checkout preflight's, the check-group orchestrator's, the book's
client-page word-count test's, the client-wasm check's,
the browser-stack patch's, the browser-host focus test's, the
client-entitlement read-back's, the updater signature read-back's, the
client notarisation script's, the check
cache's and the script-test runner's), the
Rust workspace
(`cargo clippy --all-targets --workspace -- -D warnings`
once per feature set, with and without `--all-features`,
`cargo nextest run --workspace --all-features`,
`cargo test --doc --workspace --all-features` and
`cargo doc --workspace --no-deps --all-features --document-private-items`),
the client web steps (the client's Prettier check, ESLint, `svelte-check`,
`tsc --noEmit` and then its vitest run), and the shell crate's steps (its
rustfmt check `client-tauri-fmt`, its clippy and nextest run
`client-tauri-clippy` and `client-tauri-test`, and its android warnings
check `client-android-warnings`: `cargo check --target
aarch64-linux-android` with warnings denied). The clippy, test,
doctest and doc steps each set `RUSTFLAGS=-D warnings` so a warning CI
would reject fails locally too; CI sets it once at workflow level
instead. It covers the build each step drives, and rustdoc compiles a
doctest on its own, so it does not deny warnings inside one.

`FORGE_CHECK_JOBS` caps how many of the four groups run at once; it
defaults to 4, so a machine with fewer cores sets it lower
(`FORGE_CHECK_JOBS=2 just check`). Every group runs to its own first
failure, each failing group's log tail is printed, and the verdict names
the first failing step in the gate's order, so a concurrent group cannot
hide one. Each run's per-step logs stay in their own
`target/check-logs/run.XXXXXX/` directory, printed as `logs: ...` before
the verdict.
`just check-serial` is the same gate one step at a time, for debugging a
step or running on a machine that should not carry the groups together.

When `sccache` is on `PATH`, `just` sets `RUSTC_WRAPPER` to the PATH-resolved
`command -v sccache` path (not a literal name); without
it the recipes build normally. It is never required. sccache caches
compiled objects, but its Rust hits across worktrees stay low: sccache
0.17 hashes the compiler working directory, CARGO_* env vars and Rust
command-line paths, so the same crate compiled in two worktrees misses.
`SCCACHE_BASEDIRS` (the absolute target dir, omitted when the path contains
a colon because it is a colon-separated list) is exported only by
`eval "$(just shell-env)"`, and only on macOS with a usable writable cache
root (other hosts or roots export nothing), for C/C++ path normalization,
and does not change that: exporting it changed measured cross-worktree
Rust cache hits by zero (0 hits, 28 misses before and after) in an
isolated sccache - a private sccache directory and server building the
same tree in two target dirs - while a same-tree control rebuild - cleaning
and rebuilding one of those targets - gets 28 hits.

On macOS, the recipes that eval `shell-env` seed a fresh worktree's target
directory from a content-keyed template under `/private/tmp/forge-cache`
(override with `FORGE_CHECK_CACHE`): dependencies and native build-script
output are reused, while every workspace crate and vendor patch is rebuilt
from the worktree. The root workspace and the shell crate have separate
targets (`w/<hash>/target` and `w/<hash>/shell/target`) and keys. The key
covers rust-toolchain.toml, Cargo.toml, Cargo.lock, clippy.toml,
.config/nextest.toml, .cargo/config.toml, client/src-tauri/Cargo.toml and
client/src-tauri/Cargo.lock, crates/*/Cargo.toml, the vendor tree
fingerprint, the rustc and cargo versions, RUSTFLAGS, CARGO_BUILD_TARGET,
the resolved wrapper, the workspace tag and the OS (name, arch and kernel
major). The first cold build on a machine promotes its target to the
template for the next worktree, through a shell-env recipe or a later
`eval "$(just shell-env)"`: the recipes that eval `shell-env` - clippy,
test, test-all, doctest, conformance, conformance-record-socket, doc,
check-release,
client-tauri-clippy, client-tauri-test, client-android-warnings and
check-feature-configs - call promote at the end of the recipe, and
`scripts/check_delta.sh` promotes at the end of a green slice. `install`,
`bench`, the sweep recipes, `client-tauri-bundle`, `client-release`,
`client-android-release`, `client-dev`, `engine-parity` and
`engine-parity-control` neither seed nor promote; the `npm` build step in
`client-tauri-check` is unseeded, though it calls `client-tauri-test`,
which seeds and promotes, and `client-android-check`'s tauri build is
unseeded while its `client-android-warnings` dependency seeds and promotes.
A raw cargo build into the exported `CARGO_TARGET_DIR` does not promote
itself: a later `eval "$(just shell-env)"` promotes that already-built idle
target at eval time, before the command that follows, and the eval that
precedes a raw build stamps `keyed_at` first so its output is trusted; a
target built after setting `CARGO_TARGET_DIR` by hand without an earlier
shell-env has output older than the first stamp and is not trusted, so not
a promotion source; a bare `cargo build` into `./target` lies outside the
cache root and is never a promotion source.
`eval "$(just shell-env)"` promotes to the template when the calling
worktree's key has none, then seeds the worktree's target from the template
if the target is empty; `just seed-target` runs the seed step alone without
building. The promotion candidate pool is the own target first, only when
it is this workspace's cache-root target and its recorded key is trusted
for the template key; then every cached target under the cache root's
`w/<hash>/target` (or `w/<hash>/shell/target`) whose `meta` file, written
by `shell-env` or `seed`, records the same template key and workspace and
whose recorded key is trusted, dead worktrees before live; a target at a
custom `CARGO_TARGET_DIR` outside the cache root is never a promotion
source. A target's recorded key is trusted when its seed marker
`.forge-seed-key` (written by `seed`) names that key, or its `meta` records
the key with a positive `keyed_at` epoch and some build output under a
profile root was modified at or after `keyed_at` - the profile root itself
or its `build`, `deps`, `.fingerprint` and `incremental` directories, any
file under the profile root's `.fingerprint` tree, or any file under a
`build/<pkg>/<digest>/fingerprint` tree; the seed marker wins over the
build-output requirement, so a freshly seeded target is a source even though
its copied output predates its `keyed_at` stamp; without a marker, a target
whose build output does not reach `keyed_at` is not a source. A target is
promotable when a profile root (`debug/` or `release/`, including
`<triple>/debug` and
`<triple>/release`) has a `build/` directory and cargo's profile lock files
(`.cargo-lock`, `.cargo-build-lock`, `.cargo-artifact-lock`) plus any
top-level `.cargo-lock` are not held by a running cargo build. A symlinked
target or a symlinked or unopenable lock file rejects the target as not
promotable. Symlinked profile directories are ignored: a target with no
non-symlink profile root holding a `build/` directory is skipped with a
symlinked-profile skip line if any profile root is a symlink, and with the
no-build-output line otherwise. Promote
takes a non-blocking lock on each cargo profile lock file that exists and
treats a missing one as unlocked (it never creates lock files); after the
copy it rejects the target if a new profile root appeared, an absent lock
file appeared, or a held lock file was replaced. An idle partial or failed
build that has a `build/` directory qualifies; a running build is skipped.
Promotion is
best-effort: a busy or output-less target prints a skip line and the next
candidate is tried, an unkeyed target is not a candidate, a per-candidate
copy failure prints a skip line and promote stops after two copy failures
in a row, while a disk-full or I/O copy error ends the candidate loop at
once as a global failure, and record, strip or install failures abort the
loop; any promotion failure leaves no template and prints a warning; when
no candidate qualifies, the command runs cold; shell-env still exports the
environment so the command runs unseeded when the cache root is usable,
and on an unsafe or read-only cache root it prints a warning and exports
nothing. When the cache root is usable, `eval "$(just shell-env)"` exports
`CARGO_TARGET_DIR`, `RUSTFLAGS`,
`SCCACHE_BASEDIRS` (the absolute target dir; it is a colon-separated list,
so it is omitted when the path contains a colon) and the symlink-resolved
`RUSTC_WRAPPER` when a wrapper resolves (a bare name is looked up on
`PATH`; an unset or missing wrapper is not exported and the key records
none); the wrapper's resolved path is part of the template key, so two
spellings of one sccache binary share one template and just and raw paths
share a template. `just check-cache-status` shows the cache;
`just check-cache-gc` is manual - nothing runs it automatically - so run
it after worktrees end: it reclaims dead worktree targets (a dead
target kept by a busy promotion is kept until the next run), result
markers older than 14 days (the `.ok` files under
`<cache root>/results/<suite>/<key>.ok` written by the result gates),
templates no live worktree target's `.forge-seed-key` names, stale staging
dirs older than one day (`.tmp.*` under
`t/` and `nm/`, and `.seed.*` under `w/*/` and `w/*/*/`, left behind by a
promote, seed, gc rename or client npm copy killed mid-copy), lock-reclaim
leftovers older than one day (`.lock.*.reclaim` and
`.lock.*.stale.*` under `t/`, and `.lock.reclaim`, `.lock.stale.*` and
`.lock.reclaim.stale.*` under `w/*/` and `w/*/*/`,
left by an interrupted lock reclaim or seed lock), and
node_modules templates beyond the newest two (the `nm/<key>` npm-install
clones), and never
removes live worktree targets or the current-key templates (when it cannot
compute the current template keys, gc skips the unreferenced-template
sweep with a warning).
`FORGE_CHECK_CACHE_MAX_GB` (default 25) is a reclaim target live
worktrees can exceed until they end: when gc finishes over it, it names
the live worktree targets and, when the current template keys can be
computed, the current-key templates holding the space, and exits
non-zero (the current-key holder line and the unreferenced-template
sweep are skipped when the keys cannot be computed). `just script-tests`
runs the suites in
parallel and reuses an all-pass result only while its exact inputs
(scripts/**, justfile, Cargo.toml, the git_command source, the two
forge-browser focus sources, the ui-word-count script and the tool
versions) are unchanged; `just client-test` reuses a green result the same
way, keyed on the whole tree, HEAD, lockfile, platform and tool versions;
`FORGE_NO_CHECK_CACHE=1` forces a run. The cargo template cache,
`shell-env` seeding and promotion, and the exported `SCCACHE_BASEDIRS`
apply on macOS only; the `script-tests` and `client-test` result reuse
applies on any non-CI host; none of it runs in CI (`GITHUB_ACTIONS=true`
or `CI=true`), where CI keeps its own target dir and caches. The
client's ESLint, Prettier and tsc steps cache under
`client/node_modules/.cache`, and a fresh worktree's `client/node_modules`
is cloned from a lockfile-keyed template when one exists, falling back to
`npm ci`. With several worktrees building at once, export
`CARGO_BUILD_JOBS=4` and `CMAKE_BUILD_PARALLEL_LEVEL=4` before running
checks in parallel to share the cores instead of oversubscribing them.

The gate for a pull request is CI; run these two commands locally when you
want the same set before pushing. No thread runs them - the recipes take no
machine-wide lock any more (removed 2026-11-29, so two local runs may go at
once, except a `just check-delta forge-browser` slice, which still boots the
CEF hosts), and the CEF live tests are excluded from `test-all` locally
because they boot real browser hosts; CI runs them in its `client shell and
browser host (macOS)` job, on a runner of its own. `just check` runs with
`--all-features`, so it deliberately leaves out the configuration
`install.sh` builds; `just check-feature-configs` is what compiles it, and
CI's `install config` job covers it for a PR. Beyond that
this is CI's set with five differences: CI also runs
`cargo check --release`, the client's production build with
`scripts/check_client_wasm.py` (the wasm the highlighter imports, which
`just check` never builds), `scripts/install.sh` followed by a boot of
the installed binary with no library path (the shared transcribe/ggml
libraries have to resolve from beside it, and neither local command
installs anything), and the CEF live tests (`just check` skips them
locally, as above), while `client-android-warnings` (the shell's android
step) is in `just check` alone - the vendoring its build needs refuses
non-macOS hosts, so CI runs no such job yet (issue #1959, closed as an
enhancement and tracked in #2258). The
client's steps are in here too, so the client and the server are not
separate commands, and a failure on either side lands on the same verdict
line.

CI runs each build and test job in `ci.yml` only for the paths it serves,
so a docs-only pull request does not wait for the Rust or client jobs. The
macOS clippy job serves the same paths as the Linux one, because it lints
the same source on the second platform. The client's CEF job serves every
crate in `forge-server`'s dependency graph -
`forge-browser`, `forge-server`, `forge-workspace`, `forge-store`, `forge-agent`,
`forge-env`, `forge-userdata`, `forge-gateway`, `forge-tools`,
`forge-dictate`, `forge-tts`, `forge-terminal`, `forge-capture`,
`forge-skills`, `forge-system-one`, `forge-supervise`, `forge-sdk`,
`forge-paths` and `forge-primitives` -
and the inputs
that resolve or build them: `Cargo.lock`, the root `Cargo.toml`,
`rust-toolchain.toml`, `clippy.toml`, `scripts/` and the nextest config.
One job, `ci-required`,
always runs, depends on every job in that workflow, and fails when a job
that ran failed or when a job whose paths changed was skipped. The ruleset
requires two checks: `ci-required` there, and `build site` from the docs
workflow, which runs on every pull request. A skipped job means its paths
did not move, never that the gate passed without looking.

The shell under `client/src-tauri/` is its own workspace root, so the
workspace's cargo steps do not reach it; in CI its clippy and tests are
the `client-tauri` job's, and its rustfmt check the `cargo fmt --check`
job's second invocation. `just check` reaches it through
`client-tauri-fmt` (the shell crate's own `cargo fmt --check`), the
crate's own clippy and tests (`client-tauri-clippy` and
`client-tauri-test`) and
`client-android-warnings` - the crate compiled
for `aarch64-linux-android` with warnings denied, which is what catches
desktop-only code going dead on Android - and the Unicode punctuation gate
and the client's Prettier step reach it too. The shell's shipping
configuration needs `just client-tauri-check` (which runs the tests too)
or `just client-tauri-bundle` (plus the bundles), and the first is the one
to run before handing over a change there.

A client bundles with `just client-tauri-bundle`, and carries no browser:
the engine, its driver and every profile live on the SERVER. The install
(`scripts/install.sh`) is what stages the browser there - a signed
`Forge Browser.app` beside forge's machine-local state, and the driver
stack (`node` and `@playwright/mcp`, about 140 MB) beside it. The vendoring
needs network access the first time and nothing after that, and prints the
pins it verified on every run. **The driver is patched by forge**
(`scripts/patch_browser_stack.mjs`): a chooser and dialog surface, a tab
listing that reads no renderer, a tab selected by its CDP target, and the
per-slot target scope that keeps a driver on one page. A
`PLAYWRIGHT_MCP_VERSION` bump moves the pinned excerpts beside that script
and keeps every patch; the checkers the vendor script runs fail the install
when one is missing. **The server's browser is macOS-only**: the
install stages the bundle only on Darwin, and elsewhere its browser tools
answer the no-host refusal by name. **No browser needs installing**: a
client built where the server has no engine answers the browser doors with
the server's own sentence rather than a timeout.

The run ends on a verdict line naming its own result: `[OK] check: ...`,
`[ERROR] check: <step> failed`, or `[ERROR] check: group reported nothing
(<group>)` when a group died without a report. A failing
group stops at its own first failure; the other groups still run; every
failing group's log tail is printed before the verdict; and when a step
fails, the verdict names it and the later steps in that group that did not
run. That
line is deliberately the last one written: piping the output through
`tail` reports tail's exit status rather than the recipe's, so a red gate
reads green to whoever ran it unless the result travels in the text.

Individual pieces, if you want a faster loop:

```bash
just fmt              # rewrite files to match rustfmt
just clippy           # lints only
just test-all         # whole workspace, all features
just test             # forge-sdk only
just conformance      # the socket contract record replay and the harness tests
just doctest          # compile the workspace's doctests
just doc              # rustdoc with warnings denied
just check-delta <crate>   # fmt, clippy and nextest for the named crates
just check-serial     # the whole gate, one step at a time
just client-tauri-clippy   # the shell crate's lints
just client-tauri-test     # the shell crate's tests
just client-tauri-check    # the client shell, in the shipping configuration
just client-android-check  # the Kotlin half and its unit tests
just web-image-check       # the web image's poller, entrypoint and serving tests
```

`just check-delta <crate>...` is the fast slice for a review round: each
named workspace crate's rustfmt check, both clippy feature sets and its
nextest run, the Unicode gate, and the client's steps or the shell crate's
clippy and tests when `client` or `client-tauri` is named. It is not the
gate: CI runs the full step set on the final head.

`just check-release` compiles the workspace in release mode. It is
deliberately not part of `just check`, because a second full compile is
too slow for the inner loop; it catches the errors only a release build
sees.

`just check-feature-configs` compiles the configurations nothing else
builds: the one `just install` produces - release, the test-only features
off, the server binary plus the host executable `install.sh` builds
separately - and `testing` on its own. CI goes one step further and
installs the server binary of that configuration, booting it with no
library path to prove the shared transcribe/ggml libraries resolve beside
it; the local recipe stops at compiling.
`--all-features` cannot stand in for either, because it turns every
feature on regardless and so never exercises which configuration
enables what: the install build leaving `test-helpers` off, or
`testing` having to forward it.

`just release` gates on both.

## Install the binary

```bash
just install
```

This builds `forge` from the current working tree and installs the
binary into cargo's install root, which is `~/.cargo/bin/forge`
unless you have overridden `CARGO_INSTALL_ROOT` or `CARGO_HOME`. It
builds whatever branch is checked out; it does not clone, fetch or
reset.

It also ships transcribe's shared libraries beside the binary. The
ggml builds as a shared library, because its static copy duplicates
llama-cpp-2's symbols in one Linux binary, and the loader does not search
the executable's own directory: `forge` carries a loader path naming that
directory, and the `libtranscribe` and `libggml*` files land beside it. No
environment variable is involved. A hand-rolled `cargo install` copies only
the binary and leaves one that cannot start.

The install builds into a staging root and replaces the installed binary
only once the staged copy starts with its libraries beside it; a failure
before the replacement leaves the previous binary untouched.

One side effect worth knowing about: it regenerates the zsh completion
at `~/.zsh/completions/_forge` (override the directory with
`FORGE_ZSH_COMPLETION_DIR`) and removes `~/.zcompdump*` so the next
shell picks it up. On macOS it also stages the browser host and its
driver; `FORGE_INSTALL_BROWSER=0` skips that stage.

On macOS the staged binary and its libraries are signed with a Developer
ID identity before the install - the first `Developer ID Application`
identity the machine holds, or `FORGE_SIGN_IDENTITY` to name one. The
browser host resolves the same way, also honours
`APPLE_SIGNING_IDENTITY`, and refuses to stage ad-hoc: with no identity
the install stops rather than shipping a host whose grant will not
survive its next update. Set `FORGE_BROWSER_ADHOC=1` for a local
ad-hoc host, or `FORGE_INSTALL_BROWSER=0` to skip the browser stage. The
server binary itself still installs ad-hoc when no identity is present.
The stable identity is what keeps a macOS privacy grant, Full Disk
Access among them, across updates: an ad-hoc build gets a new cdhash on
every install and macOS treats each one as a different app.

`just release <version>` installs this binary too, and publishes the
release. It bumps the workspace and the client's manifest to the same
number, commits and tags them, then installs the server binary through
this same script, builds and installs the client over
`/Applications/forge.app`, and stages the Android release APK and the web
archive. Only then does it push `main` with the tag and create the GitHub
release with every asset the update path reads; the push and the publish
are last because they are the only irreversible steps. The binary goes
first, so a failure later in the sequence - a client that does not quit
when the release asks it to, a missing Android keystore or toolchain -
cannot leave it stale. The install replaces the on-disk binary; a
running forge picks the new one up at its next restart. A failure after
the tag aborts the release with the tag cut; each half re-runs alone with
the tree still at the tag (`just install`, `just client-release <version>`,
`just client-android-release <version>`, `just client-web-release
<version>`), and a release whose tag was cut but not yet pushed finishes
with `just release-push-guard <version>` - the destination-anchored push,
never a raw `git push` - and `just publish <version>`; a release whose
tag was already pushed finishes with `just publish <version>` alone, while
re-running `just release` refuses because the tag exists.

## First run

forge needs a `forge.toml` before it can start. Create
`<config_dir>/forge/forge.toml` with at least one org containing one
project, and at least one account. The
[configuration reference](./configuration.md) has a complete example.

```bash
forge              # reopen the projects left open
forge <PROJECT>    # open a specific project by its forge.toml name
```

Useful flags:

| Flag | Effect |
|---|---|
| `--new` | Start every boot session fresh instead of resuming. Only affects the startup wave. |
| `--log-file <PATH>` | Write tracing diagnostics to a file. |
| `--log-filter <FILTER>` | Tracing filter directives, for example `info,bridge.sdk=trace`. Overrides `--diagnostics-preset`, and falls back to `RUST_LOG` when omitted. |
| `--diagnostics-preset <NAME>` | A named logging preset: `runtime`, `session`, `bridge` or `full`. Ignored when `--log-filter` is given. |
