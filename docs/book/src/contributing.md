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
When `sccache` is on `PATH`, the recipes export `RUSTC_WRAPPER=sccache` so
compiled objects are shared across worktrees and branches; without it they
build normally.

On macOS the cargo recipes seed a worktree's target from a content-keyed
template under `/private/tmp/forge-cache` (override with
`FORGE_CHECK_CACHE`; separate targets and keys for the root workspace and
the shell crate), reusing dependencies and native build-script output while
every workspace crate rebuilds from the worktree; `just check-cache-status`
shows it. `just check-cache-gc` is manual - nothing runs it automatically -
so run it after worktrees end: it reclaims dead worktree targets, result
markers older than 14 days, templates no live seed references, stale
staging dirs and node_modules templates beyond the newest two, and never
removes live worktree targets or the current-key templates.
`FORGE_CHECK_CACHE_MAX_GB` (default 25) is a reclaim target live worktrees
can exceed until they end: when gc finishes over it, it names the live
worktree targets and current-key templates holding the space and exits
non-zero. `just script-tests` and
`just client-test` reuse a green result only while their exact inputs are
unchanged (`FORGE_NO_CHECK_CACHE=1` forces a run); none of this applies in
CI. With several worktrees building at once, export `CARGO_BUILD_JOBS=4`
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
