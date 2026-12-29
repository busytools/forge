# Contributing to forge

Patches are welcome. This is short on purpose.

## Before you start

forge was written for one person's use and is macOS-first. It is
usable and readable as open source, but it has not been generalised for
arbitrary deployments, and some behaviour is opinionated because it was
only ever meant to serve one workflow. If a change would broaden the
scope rather than fix or improve what is there, open an issue first so
we can agree the direction before you write it.

## Run the checks

```bash
just check
```

That is `cargo fmt --check`, the Unicode punctuation gate, the
orchestrator/thread rename sweep (`rename-sweep`), the book's
client-page word-count gate, the scripts' own tests, the shell crate's
rustfmt check (`client-tauri-fmt`), the
client's Prettier check, ESLint, `svelte-check` and
`tsc --noEmit` and then its vitest run, the shell crate's clippy and tests
(`client-tauri-clippy`, `client-tauri-test`), its android warnings
check (`client-android-warnings`),
`cargo clippy --all-targets --workspace -- -D warnings` once
per feature set (with and without `--all-features`),
`cargo nextest run --workspace --all-features`,
`cargo test --doc --workspace --all-features`, and
`cargo doc --workspace --no-deps --all-features
--document-private-items`, all with
`RUSTFLAGS=-D warnings` on the clippy, test, doctest and doc steps. That
flag covers the build each step drives, and rustdoc compiles a doctest on
its own, so it does not deny warnings inside one. This is CI's set minus
the jobs a checkout cannot carry - CI runs `cargo check --release`, the
client build's `scripts/check_client_wasm.py` step (`just check` builds no
frontend), its install-and-boot proof (`scripts/install.sh`, then a boot
of the installed binary with no library path), and the image workflow,
which builds and exercises
the web image on the commits that touch it - and plus the android warnings
check CI cannot run yet (`client-android-warnings`; it needs the Android
NDK's target installed, so the CI side is #1959, closed as an enhancement
and tracked in #2258). CI also runs the workspace clippy on a macOS
runner, which lints the `cfg(target_os = "macos")` arms a Linux run
compiles out; `just check` covers them only when it runs on macOS. The
piecewise
client gates
are `just client-tauri-check`, `just client-android-check` and `just
web-image-check`.

The gate for a pull request is CI: its jobs run the same step set, plus
`install config: check and installed binary`. Push the branch and watch the
run. No thread runs `just check`, `just check-serial`, `just check-delta`
or `just check-feature-configs` - the recipes take no machine-wide lock any
more (removed 2026-11-29, so several may run beside each other, with the one
exception below), but a thread running the full gate would only duplicate CI
while it waits. A maintainer may run them. `just check` runs its four independent groups
concurrently - the fast checks, the Rust workspace, the client web steps
and the shell crate's steps - capped by `FORGE_CHECK_JOBS` (default 4; set
it lower on a smaller machine). Every group runs to its own first failure,
a failing group's log tail is printed, and the verdict names the first
failing step; each run's per-step logs stay in their own
`target/check-logs/run.XXXXXX/` directory, printed as `logs: ...` before
the verdict. `just check-serial` is the same gate one step at a time, for
debugging. The CEF live tests are excluded from `test-all` locally - they
boot real browser hosts, and two local runs would boot them into each
other - and CI runs them in its `client shell and browser host (macOS)`
job, on a runner of its own (they are macOS-only, so the ubuntu `cargo
nextest` job cannot run them). A `just check-delta forge-browser` slice
still boots them, so that one runs alone. When
`sccache` is on `PATH`, the recipes set `RUSTC_WRAPPER` to the PATH-resolved
`command -v sccache` path (not a literal name); without
it they build normally. sccache caches compiled objects, but its Rust hits
across worktrees stay low: sccache 0.17 hashes the compiler working
directory, CARGO_* env vars and Rust command-line paths, so the same crate
compiled in two worktrees misses. `SCCACHE_BASEDIRS` (the absolute target
dir, omitted when the path contains a colon because it is a colon-separated
list) is exported only by `eval "$(just shell-env)"`, and only on macOS
with a usable writable cache root (other hosts or roots export nothing),
for C/C++ path normalization, and does not change that: exporting it
changed measured cross-worktree Rust cache hits by zero (0 hits, 28
misses before and after) in an isolated sccache - a private sccache
directory and server building the same tree in two target dirs - while a
same-tree control rebuild - cleaning and rebuilding one of those targets -
gets 28 hits.

On macOS the recipes that eval `shell-env` seed a worktree's target from a
content-keyed template under `/private/tmp/forge-cache` (override with
`FORGE_CHECK_CACHE`; separate targets and keys for the root workspace and
the shell crate), reusing dependencies and native build-script output while
every workspace crate rebuilds from the worktree; `just check-cache-status`
shows it. The key covers rust-toolchain.toml, Cargo.toml, Cargo.lock,
clippy.toml, .config/nextest.toml, .cargo/config.toml,
client/src-tauri/Cargo.toml and client/src-tauri/Cargo.lock,
crates/*/Cargo.toml, the vendor tree fingerprint, the rustc and cargo
versions, RUSTFLAGS, CARGO_BUILD_TARGET, the resolved wrapper, the workspace
tag and the OS (name, arch and kernel major). The first cold build promotes
its target to the template for the next worktree, through a shell-env
recipe or a later `eval "$(just shell-env)"`: the recipes that eval
`shell-env` - clippy, test, test-all, doctest, conformance,
conformance-record-socket, doc, check-release, client-tauri-clippy,
client-tauri-test, client-android-warnings and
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
share a template. `just check-cache-gc` is manual - nothing runs it automatically -
so run it after worktrees end: it reclaims dead worktree targets (a dead
target kept by a busy promotion is kept until the next run), result markers
older than 14 days (the `.ok` files under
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
`FORGE_CHECK_CACHE_MAX_GB` (default 25) is a reclaim target live worktrees
can exceed until they end: when gc finishes over it, it names the live
worktree targets and, when the current template keys can be computed, the
current-key templates holding the space, and exits non-zero (the current-key
holder line and the unreferenced-template sweep are skipped when the keys
cannot be computed). `just script-tests` and
`just client-test` reuse a green result only while their exact inputs are
unchanged (`FORGE_NO_CHECK_CACHE=1` forces a run). The cargo template
cache, `shell-env` seeding and promotion, and the exported
`SCCACHE_BASEDIRS` apply on macOS only; the result reuse applies on any
non-CI host; none of it runs in CI (`GITHUB_ACTIONS=true` or `CI=true`),
where CI keeps its own target dir and caches. With several worktrees
building at once, export `CARGO_BUILD_JOBS=4`
and `CMAKE_BUILD_PARALLEL_LEVEL=4` before running checks in parallel to
share the cores instead of oversubscribing them.

`just check-feature-configs` compiles the two server configurations nothing
else builds - the release one `just install` and `install.sh` produce, with
the test-only features off, the host executable included, and `testing`
on its own. `just check` runs with `--all-features`, which turns every
feature on regardless and so never catches what that configuration leaves
out. CI's `install config` job covers that configuration for a PR.

For a review round, `just check-delta <crate>...` runs the fast slice on
the crates a change touches: their rustfmt check, the Unicode gate, both
clippy feature sets and nextest, plus the client's steps or the shell
crate's clippy and tests when `client` or `client-tauri` is named. It is a
slice, not the gate: CI runs the full step set on the final head.

CI runs each build and test job in `ci.yml` only for the paths it serves,
and one job, `ci-required`, always runs, depends on every job in that
workflow, and fails when a job that ran failed or when a job whose paths
changed was skipped. The ruleset requires two checks: that aggregate and
`build site`, the docs workflow's build, which runs on every pull request.

The shell under `client/src-tauri/` is its own workspace root, so the
workspace's cargo steps do not reach it; in CI its clippy and tests are the
`client-tauri` job's, and its rustfmt check the `cargo fmt --check` job's
second invocation. `just check`
reaches it through `client-tauri-fmt` (the shell crate's own `cargo fmt
--check`), the crate's own clippy and tests (`client-tauri-clippy` and
`client-tauri-test`) and `client-android-warnings` - the crate compiled
for `aarch64-linux-android` with warnings denied, which is what catches
desktop-only code going dead on Android - and the Unicode punctuation gate
and the client's Prettier step reach it too. The shell's shipping
configuration needs `just client-tauri-check` (which runs the tests too)
or `just client-tauri-bundle` (plus the bundles), and the first is the one
to run before handing over a change there.

The last line it prints is its verdict: `[OK] check: ...`,
`[ERROR] check: <step> failed`, or `[ERROR] check: group reported nothing
(<group>)` when a group died without a report. The prefix names the recipe:
`check:`, `check-serial:` or `check-delta:`. A failing
group stops at its own first failure; the other groups still run; every
failing group's log tail is printed before the verdict; and when a step
fails, the verdict names it and the later steps in its group that did not
run. Read that line rather
than a pipeline's exit status: piping `just check` through `tail` reports
tail's status, not the recipe's.

A client page root is named for its page - `files-page`, `board-page` -
never a bare noun: the sheet is shared by every surface, and
`client/src/page-roots.test.ts` fails a root that is not `<page>-page`.
The routes with no page-scoped root of their own - home, connect, notFound
and the dev fixture - draw the shared `.wrap` root instead. A rename
carries its descendant selectors and the page's component-scoped styles
with it, or the page loses its layout.

The toolchain comes from `rust-toolchain.toml`; rustup applies it
automatically. Tests run through `cargo nextest`, not `cargo test`.

## House rules

**Lints.** Clippy runs at `pedantic`, denied. On top of that,
`unwrap`, `expect`, `panic`, `exit`, `todo` and `unimplemented` are
denied, and `unsafe_code` is forbidden workspace-wide. The client
shell crate, a workspace root of its own, mirrors that table and denies
`unsafe_code` with scoped allows in five FFI modules: `chords.rs`,
`mic/screen.rs`, `biometric/macos.rs`, `notify/macos.rs` and the
look-driver-only `look.rs`.
`clippy.toml` relaxes `unwrap`, `expect` and `panic` in tests; `exit`,
`todo` and `unimplemented` stay denied everywhere. Reach for `Result` rather than
an allow; an allow on production code is treated as debt
rather than a fix.

**No `mod.rs`.** A module file sits next to its directory:
`foo.rs` alongside `foo/`.

**Unicode punctuation is gated in CI.** Em-dashes, en-dashes,
horizontal bars and curly quotes are rejected across the source, docs
and config file types; `scripts/check_no_unicode_punctuation.py`
carries the current list. Use a spaced hyphen, a comma, or two
sentences. Ellipsis is allowed, because a view uses it as a
truncation glyph.
When a banned codepoint is genuinely required, write the escape form
(`"\u{2014}"`) rather than the literal character. Run
`just unicode-punct-check` to see what it would flag.

**Tests come first where the shape is obvious.** Write the failing
test, watch it fail, implement, watch it pass. For exploratory
refactors, integration coverage is enough. Keep the test count small
and the coverage complete: one test per property, not one per variation
you could construct.

**Comments are for why, not what.** The code says what it does. A
comment earns its place when a future reader would otherwise ask why,
or when it records an external constraint or an API quirk that is not
visible locally.

**Socket wire changes regenerate the contract record.** If you change a
session-socket command, update, subject or snapshot field, regenerate the
record with `just conformance-record-socket`, read the diff against the
client, and keep `socket_replay` green. See
[the wire contract page](https://busytools.github.io/forge/wire-contract.html)
for the details.

**UI changes update the book's `docs/book/src/ui/client/` pages in the
same pull request.** Those pages are the visual record of every surface
the client can render, and they are scoped to current state, so they
must never describe something the code does not ship.

**A change that makes a page under `docs/book/` false updates it in the
same pull request.** That directory is the published documentation, along
with the workspace rustdoc published beside it, and both deploy on every
push to `main`, so a page left behind is republished wrong within minutes
of the merge.

## Commits

Short, imperative subjects that say what the commit does: `fix auth
timeout`, not `fixes for the auth stuff` and not `review feedback`.

One logical unit per commit, each standing alone as something that
could be reviewed or reverted on its own. Do not split a change into
"add the infrastructure" and "use it" when the first half does nothing
by itself, and do not merge unrelated concerns to shrink the count.

Version bumps go in their own commit, separate from the substantive
change.

## Pull requests

Say what the change does and why, in prose, in as few sentences as it
needs. Link the issue it closes. CI has to be green.

Keep the diff to what was discussed. A pull request that is correct but
three times larger than the problem is harder to review than one that
is smaller and slightly incomplete.

A pull request that deletes a subsystem sweeps the open issues for its
subject in the same cut - `gh issue list --state open --search
'<subject>'` - closing a defect that died with the removal, re-pointing
one whose subject outlives it, and leaving the rest alone (CLAUDE.md,
hard rule 27).

## Where code goes

The workspace is twenty-two crates with a strictly acyclic dependency graph,
and putting something in the wrong one is the most common structural
review comment. The
[architecture page](https://busytools.github.io/forge/architecture.html)
has the placement guide; the short version is that audio and speech
recognition go in `forge-dictate`, text-to-speech goes in `forge-tts`,
microphone capture - the device, its plan, the
resampler and the frames - goes in `forge-capture`,
a shipped asset, the table that names one, or the skill runtime machinery
goes in `forge-skills`,
decision-model I/O goes in `forge-system-one`,
a terminal's PTY, screen model and command marks go in `forge-terminal`,
the durable redb store, its tables and their own row shapes go in `forge-store`,
cross-crate types go in `forge-primitives`, machine-local path helpers go in
`forge-paths`, live environment probes go in
`forge-env`, on-disk Claude user data goes in `forge-userdata`,
provider credentials, probes, account selection and account
health go in `forge-gateway`,
integration clients, matching, held asks and tools, inbound or outbound,
and the cron scheduler's policy and fire pass, go in `forge-tools` (its
durable schedules live in `forge-store`; Gotify's tools are the exception
and still live in the workspace; a forge tool family implements
`forge-tools`'s host-native tool seam (`native::host::HostTool` /
`HostToolProvider`), while a native tool moved out of the
`claude-headless` port (the built-in engine binary that implements the
host ports those tools were moved out of) goes in `forge-tools`'s `native`
module),
anything speaking stream-json goes in `forge-sdk`, OAuth and Anthropic
API talk go in `forge-agent::cloud` (the rest of environment and I/O is
split above between `forge-env` and `forge-userdata`), multi-session
orchestration goes in
`forge-workspace`, the browser the sessions drive goes in
`forge-browser`, a session record as a view sees it goes in
`forge-server`, and anything a person sees goes in the client under
`client/`. A further view is a crate of its own, built against that
socket. The
architecture page also carries the view surface - the verbs a view
reads the core through. All of them are built in
`forge-server`, and a read only one view makes is still a plain
`forge-workspace` method.
