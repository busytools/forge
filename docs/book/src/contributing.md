# Contributing

The full contributor guide lives in
[`CONTRIBUTING.md`](https://github.com/busytools/forge/blob/main/CONTRIBUTING.md)
at the repository root. This page is the short version and the
pointers.

## The gate

The gate for a pull request is CI: push the branch and watch the run. The
two commands below are the same step set run locally, if you want the
answer before you push:

```bash
just check
just check-feature-configs
```

`cargo fmt --check`, the Unicode punctuation gate, the orchestrator/thread
rename sweep (`rename-sweep`), the book's client-page word-count gate
(`ui-word-count`), the scripts' own tests, the shell crate's rustfmt check
(`client-tauri-fmt`), the client's
Prettier check, ESLint, `svelte-check` and
`tsc --noEmit` and then its vitest run, the shell crate's clippy and tests
(`client-tauri-clippy`, `client-tauri-test`), its android
warnings check (`client-android-warnings`),
clippy with warnings denied, `cargo nextest run --workspace --all-features`,
`cargo test --doc --workspace --all-features`, and `cargo doc`. CI's set
minus its `cargo check --release` job, the client build's
`scripts/check_client_wasm.py` step (`just check` builds no frontend), and
its install-and-boot proof (`scripts/install.sh`, then a boot of the
installed binary with no library path, which neither local command runs),
plus the android warnings check CI cannot run yet
(`client-android-warnings`; its vendoring refuses non-macOS hosts - #1959,
closed as an enhancement and tracked in #2258). CI also runs the workspace
clippy on a macOS runner, which lints the `cfg(target_os = "macos")` arms
a Linux run compiles out; `just check` covers them only when it runs on
macOS.

`just check-feature-configs` compiles the configuration `install.sh`
builds, which `just check`'s `--all-features` run never exercises; CI's
`install config: check and installed binary` job covers it on every pull
request. `just check` runs its four independent groups
concurrently - the fast checks, the Rust workspace, the client web steps
and the shell crate's steps - capped by `FORGE_CHECK_JOBS` (default 4; set
it lower on a smaller machine). Every group runs to its own first failure,
a failing group's log tail is printed, and the verdict names the first
failing step; each run's per-step logs stay in their own
`target/check-logs/run.XXXXXX/` directory, printed as `logs: ...` before
the verdict.
`just check-serial` is the same gate one step at a time, for debugging.
When `sccache` is on `PATH`, the recipes set `RUSTC_WRAPPER` to the
PATH-resolved `command -v sccache` path (not a literal name); without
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

A fresh worktree has no `client/node_modules`; each client step installs it
first when it is missing or older than `package-lock.json` - cloning the
lockfile-keyed template under the cache root on macOS when one exists and
running `npm --prefix client ci` otherwise (which also promotes the
template for the next worktree) - so the first `just check` there runs
whole rather than stopping at the Prettier step.

The shell under `client/src-tauri/` is its own workspace root, so the
workspace's cargo steps do not reach it; in CI its clippy and tests are the
`client-tauri` job's, and its rustfmt check the `cargo fmt --check` job's
second invocation. `just check`
reaches it through `client-tauri-fmt` (the shell crate's own `cargo fmt
--check`), the crate's own clippy and tests (`client-tauri-clippy` and
`client-tauri-test`) and `client-android-warnings` (the crate compiled for
`aarch64-linux-android` with warnings denied, which is what catches
desktop-only code going dead on Android); the Unicode punctuation gate and
the client's Prettier step reach it too.
`just client-tauri-check` builds the shipping configuration (and runs the
tests) and `just client-tauri-bundle` adds the bundles.
`just client-android-check`
compiles the Kotlin half and runs its unit tests, because nothing else
reaches that code; it needs the Android SDK and a JDK.

The last line it prints is its verdict, `[OK] check: ...` or
`[ERROR] check: <step> failed`, or `[ERROR] check: group reported nothing
(<group>)` when a group died without a report. A failing group stops at
its own first failure; the other groups still run; every failing group's
log tail is printed before the verdict; and the verdict names the first
failing step and the later steps in that group that did not run. Read that line rather
than a pipeline's exit status: piping `just check` through `tail` reports
tail's status, not the recipe's.

## The book's own gate

`docs/book/ui-word-count.sh` measures every
`docs/book/src/ui/client/*.md` page against its recorded prose count in
`docs/book/ui-word-count.baseline`, ignoring mockups and collapsed
blocks. A page may shrink freely; a page over its baseline, missing from
the baseline, or a baseline entry whose page is gone fails the gate.
Growing, adding or removing a page is a deliberate baseline edit in the
same pull request, and `--record` rewrites the baseline from the current
pages. `just ui-word-count` runs the gate, and `just check` runs that
step.

## The rules that bite first

- **Clippy runs at `pedantic`, denied.** `unwrap`, `expect`, `panic`,
  `exit`, `todo` and `unimplemented` are denied, and `unsafe_code` is
  forbidden workspace-wide. The client shell crate, a workspace root of
  its own, mirrors the table and denies `unsafe_code` with scoped allows in
  five FFI modules - `chords.rs`, `mic/screen.rs`, `biometric/macos.rs`,
  `notify/macos.rs` and the look-driver-only `look.rs`. `clippy.toml` relaxes `unwrap`,
  `expect` and `panic` in tests; the other three stay denied everywhere.
- **No `mod.rs`.** `foo.rs` sits next to `foo/`.
- **`WARN` and `ERROR` are for forge's own problems.** A session's own
  work, its tool call failing or its command exiting non-zero, is
  information about that session and belongs at `debug`. A line that
  does claim a problem names the session, the org, the model, the
  account or the path, whichever apply, and carries an `event_name`.
- **No em-dashes, en-dashes, horizontal bars or curly quotes** across
  the scanned source, docs and config file types. CI rejects them.
  Ellipsis is allowed. `just unicode-punct-check` shows what would be
  flagged.
- **Socket wire changes regenerate the contract record.** See
  [the wire contract](./wire-contract.md).
- **UI changes update the [UI surface pages](./ui/client/index.md) in the
  same pull request.**
- **Changes that make a page here false update it in the same pull
  request.** This site deploys on every push to `main`, so a page left
  behind is republished wrong within minutes of the merge.

## Where does my code go?

The [architecture page](./architecture.md) has the placement guide.
Bias toward the deeper crate when unsure.

## Commits and pull requests

Short imperative subjects saying what the commit does. One logical unit
per commit. Version bumps in their own commit. Pull request
descriptions are prose, as short as the change allows, linking the
issue they close.
