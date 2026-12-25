# forge workspace task runner.
# Most recipes are thin wrappers over cargo; see CLAUDE.md for policy.

# sccache, when installed, caches compiled objects; Rust hits across
# worktrees stay low because sccache 0.17 hashes the compiler working
# directory, CARGO_* env vars and Rust command-line paths. Empty is what
# cargo treats as no wrapper, so a machine without it builds normally.
sccache := `command -v sccache || true`
export RUSTC_WRAPPER := sccache

# Default: show the available recipes.
default:
    @just --list

# The local check cache. `scripts/check_cache.sh` seeds a worktree's cargo
# target from a content-keyed template, reuses exact-input results and
# reclaims what is dead; nothing in it runs in CI.
shell-env:
    @"{{justfile_directory()}}/scripts/check_cache.sh" shell-env

target-dir:
    @"{{justfile_directory()}}/scripts/check_cache.sh" target-dir

seed-target:
    @"{{justfile_directory()}}/scripts/check_cache.sh" seed

check-cache-status:
    @"{{justfile_directory()}}/scripts/check_cache.sh" status

check-cache-gc *args:
    #!/usr/bin/env bash
    set -euo pipefail
    set -- {{quote(args)}}
    case "${1:-}" in
        "") exec "{{justfile_directory()}}/scripts/check_cache.sh" gc ;;
        --dry-run) exec "{{justfile_directory()}}/scripts/check_cache.sh" gc --dry-run ;;
        *)
            echo "usage: just check-cache-gc [--dry-run]" >&2
            exit 2
            ;;
    esac

# Format check (no writes).
fmt-check:
    cargo fmt --check

# Ellipsis U+2026 is allowed. The feed's doc fixtures are excluded. See the
# script for the full rationale + the `\u{2014}` escape recipe when a codepoint
# is functionally required (render glyph).
#
# Forbid em-dash / en-dash / horizontal-bar / curly quotes in forge-authored source.
unicode-punct-check:
    ./scripts/check_no_unicode_punctuation.sh

# The book's client pages against their recorded prose counts. A page may
# shrink freely; growing, adding or removing one edits
# docs/book/ui-word-count.baseline in the same pull request.
ui-word-count:
    ./docs/book/ui-word-count.sh

# The scripts' own tests. `update_manifest.py` writes the one file every
# installed client reads for updates, and nothing else in the gate exercises
# it: a hash taken from the wrong archive, or a block dropped outright, would
# otherwise ship silently. `check_groups.sh` decides what a red gate says and
# whether a dead group counts as a pass. Stdlib python, like the Unicode
# gate's own script.
#
# Run the scripts' own tests.
script-tests:
    #!/usr/bin/env bash
    set -euo pipefail
    exec "{{justfile_directory()}}/scripts/run_script_tests.sh" \
        test_update_manifest test_client_deps test_quit_running_client \
        test_require_main test_release_ssh test_check_groups \
        test_ui_word_count test_check_client_wasm test_browser_stack_patch \
        test_browser_host_focus test_check_client_entitlements \
        test_check_updater_signature test_browser_host_signature \
        test_stage_browser_host test_notarize_client test_check_cache \
        test_run_script_tests

# Rewrite files to match rustfmt. The shell is a workspace root of its own,
# so it takes its own invocation.
fmt:
    cargo fmt
    cargo fmt --manifest-path client/src-tauri/Cargo.toml

# Mirrors CI's two clippy invocations. `RUSTFLAGS=-D warnings` matches
# CI's workflow-level env (#257); the `-- -D warnings` after the
# dash-dash applies to clippy's own lints and the env covers everything
# else cargo invokes (rustc compile warnings on test/example/bin targets
# that clippy might let through).
#
# Both feature sets run because neither covers the other: with
# `--all-features` nothing compiles the `cfg(not(feature = ...))`
# branches, and without it a feature-gated module goes uncompiled.
# Every other job in CI is already on the flag, so the bare invocation
# is the only thing keeping the default build linted at all.
#
# Lint everything (lib, tests, examples, bins) with warnings as errors.
clippy:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env)"
    RUSTFLAGS="-D warnings" cargo clippy --all-targets --workspace -- -D warnings
    RUSTFLAGS="-D warnings" cargo clippy --all-targets --workspace --all-features -- -D warnings
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# `RUSTFLAGS=-D warnings` mirrors CI; without it the test-target
# compile is less strict than CI and an unused-import in a test mod
# would pass local but fail CI.
#
# Run the forge-sdk test suite via nextest.
test:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env)"
    RUSTFLAGS="-D warnings" cargo nextest run -p forge-sdk
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# Mirrors CI's `cargo nextest run --workspace --all-features` so feature-
# gated test mods that CI runs aren't silently skipped locally, EXCEPT the
# `cef-live` binaries: they boot real CEF hosts, and two local runs would boot
# them into each other. They are excluded here and run in CI's `client shell
# and browser host (macOS)` job, where every run gets its own runner. That
# exclusion is what lets local gates
# run in parallel with no machine-wide lock (removed 2026-11-29).
# `RUSTFLAGS=-D warnings` mirrors CI's workflow-level env (#257).
#
# Run tests across the whole workspace (includes forge-test-harness replay).
test-all:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env)"
    RUSTFLAGS="-D warnings" cargo nextest run --workspace --all-features \
        -E 'not (binary(veto_live) or binary(input_live) or binary(frame_roundtrip) or binary(record_live) or binary(audio_live) or binary(download_live) or binary(file_live) or binary(click_live) or binary(host_bundle) or binary(reap_live) or binary(tabs_live) or binary(popup_live) or binary(browser_service) or binary(browser_custom_live) or binary(surface_parity_live) or binary(autofill_live) or binary(webauthn_live) or binary(opener_bridge_live) or binary(dialog_live) or binary(focus_live))'
    # One built binary must start beside the staged transcribe libraries: a
    # stage the loader rejects would otherwise surface as dozens of unrelated
    # headless-test failures. The staging is dyld's, so it is macOS-only. The
    # path follows the layout install.sh supports: a target-triple build
    # stages under target/<triple>/<profile>.
    if [ "$(uname -s)" = "Darwin" ]; then \
        binary="${CARGO_TARGET_DIR:-target}${CARGO_BUILD_TARGET:+/$CARGO_BUILD_TARGET}/debug/forge"; \
        [ -x "$binary" ] || { echo "test-all: no built forge at $binary to smoke the staged libraries"; exit 1; }; \
        env -u LD_LIBRARY_PATH -u DYLD_LIBRARY_PATH -u DYLD_FALLBACK_LIBRARY_PATH "$binary" --version > /dev/null; \
    fi
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# `cargo nextest run` executes no doctest and `cargo check --all-targets`
# builds none, so without this step the Rust fences under `crates/*/src/`
# are compiled by nothing. `forge-sdk`'s minimal example is the only one
# today, and it is what that crate's published rustdoc opens with.
# `--workspace` rather than `-p forge-sdk` so the next crate to grow one is
# covered too. Mirrors CI's step, which sits in the nextest job so the
# dev-profile build it needs is warm; `RUSTFLAGS=-D warnings` mirrors CI's
# workflow-level env (#257).
#
# No `RUSTDOCFLAGS`, and not by omission: rustdoc compiles the doctest and
# `RUSTFLAGS` does not reach it, while `RUSTDOCFLAGS` does and still does
# not fail the compile on a lint - a doctest carrying a `non_snake_case`
# function passes under it, where the same code under rustc does not.
#
# Compile the workspace's doctests (`no_run` fences compile without running).
doctest:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env)"
    RUSTFLAGS="-D warnings" cargo test --doc --workspace --all-features
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# `RUSTFLAGS=-D warnings` mirrors CI's workflow-level env (#257).
#
# Run the socket-contract record replay and the harness tests.
conformance:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env)"
    RUSTFLAGS="-D warnings" cargo nextest run -p forge-test-harness
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# The orchestrator/thread rename gate (spec 03 section 7). The identifier
# greps are hard gates; the whole-word remainder prints for review against the
# generic senses and the documented exceptions. The script's planted-word
# control runs first and fails the gate when the patterns stop matching, so a
# clean run states the sweep can still go red. It runs in `just check` and in
# CI's rename sweep job.
rename-sweep:
    scripts/rename-sweep.sh

# Rewrite the socket contract records from the current code. Run
# deliberately, then READ the diff against the client before committing
# it: what this writes is what the encoder currently emits, and a record
# generated blind pins a wrong shape exactly as well as a right one.
#
# A field that moved here is a page that draws blank, so the question the
# diff answers is "which client read follows this", not "does this look
# plausible".
conformance-record-socket:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env)"
    RUSTFLAGS="-D warnings" cargo nextest run -p forge-test-harness --test socket_replay \
        --no-tests=fail --run-ignored ignored-only write_the_socket_records
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# Runs the 15-clip fixture corpus through the whole dictation pipeline and
# rewrites `crates/forge-dictate-bench/bench/<machine>.toml`. Commit the result:
# the file is the trend, and its diff is the signal.
#
# It measures the models the LIVE roles resolve to on this machine - the
# config key else the compiled pin - not the pins directly, and it fails
# rather than falling back when that resolution cannot be read. The store is
# read off a copy, because a running forge holds the live one.
#
# NEVER FETCHES. Absent weights fail with a message rather than pulling 3 GB,
# because a benchmark - or a cron - that quietly downloads that much is a
# surprise. Run `prepare()` first if it complains.
#
# Non-interactive and roughly 5 seconds, so a scheduled run is cheap. Each
# figure is held to a deadband measured from 14 runs on an unchanged tree, so
# an unchanged pipeline leaves the file byte-identical and there is nothing
# to commit. The raw unsettled numbers print on every run regardless - the
# file is the trend, stdout is the truth.
#
# The corpus runs alone, selected by exact name. The binary also carries a
# model-load measurement (`model_load_cold_warm`), and `--no-capture` runs a
# binary's tests serially, corpus first: that measurement's `first (cold)`
# pass here would be guaranteed warm - a cold figure that is not one - and
# this recipe would carry a 3 GB load it does not need. The load measurement
# has its own invocation, in its own doc comment.
#
# Benchmark the corpus and rewrite this machine's results file.
bench:
    RUSTFLAGS="-D warnings" cargo nextest run -p forge-dictate-bench --test bench --run-ignored all --no-capture -E 'test(=bench_corpus)'

# The dictation exploration sweep, run by the monthly model-portfolio-review
# skill. Refreshes the transcribe.cpp catalogue feed, diffs `(variant, quant)`
# against the tested state under the bench cache, takes at most two ASR
# candidates within the budget (`DICTATE_SWEEP_BUDGET_BYTES`, default 2 GiB),
# downloads each into `<app-support>/dictate-bench/` (on macOS,
# `~/Library/Application Support/forge/dictate-bench/`) - never the models
# directory - and benches it over the saved takes and the known-word tiers.
#
# The table prints one row per model: tier, clips, audio seconds, WER where
# the words are known, term accuracy where the corpus has it, mean
# divergence on the takes, realtime factor, and the takes where a
# candidate's words differ from the in-use model's, with both texts.
#
# The plan's three questions are answered per candidate: (a) the candidate
# with the normalizer against the live ASR, (b) the candidate without the
# normalizer against the live ASR+normalizer pair, and (c) whether the
# normalizer improved it. A tier with no WER answers "not measured", never
# "does not beat". A candidate that fails the load smoke is reported
# unloadable and deleted, never benched; a transient fetch or download
# failure is reported and not recorded, so the next run retries it; one
# that clears (a) or (b) is a proposal and kept. Nothing here switches a
# role, and nothing writes the live redb or the server's catalogue cache:
# the results land in `results.json` under the bench cache.
#
# The direct Hugging Face search is a fallback, not the primary. It runs
# only when `DICTATE_SWEEP_DIRECT` is set to any value and the feed has
# nothing new; every direct hit is marked unverified and must pass the load
# smoke before it is benched.
#
# Ignored by CI, like `just bench`: it needs the live models on disk and the
# network. A run that finds nothing new downloads nothing and says so.
dictate-sweep:
    RUSTFLAGS="-D warnings" cargo nextest run -p forge-dictate-bench --test dictate_sweep --run-ignored all --no-capture -E 'test(=dictate_sweep)'

# The sweep's discovery dry run: refresh the feed, diff it against the
# tested state, and print the candidates and the reasons for what was left
# out. Downloads nothing. `DICTATE_SWEEP_DIRECT` set to any value also
# prints the direct Hub fallback's hits, each marked unverified.
dictate-sweep-dry:
    RUSTFLAGS="-D warnings" cargo nextest run -p forge-dictate-bench --test dictate_sweep --run-ignored all --no-capture -E 'test(=dictate_sweep_discovery)'

# The live-model bench alone: the installed ASR+normalizer pair and the ASR
# without its normalizer, over the saved takes and the known-word tiers.
# No feed refresh and no download; its report is `live-results.json`, so a
# live run never overwrites the full run's `results.json`.
dictate-sweep-live:
    RUSTFLAGS="-D warnings" cargo nextest run -p forge-dictate-bench --test dictate_sweep --run-ignored all --no-capture -E 'test(=dictate_sweep_live)'

# The speaking-loop sweep's discovery dry run: prints the live speaking
# variant and its source (`config` or `pin`), the Kokoro ONNX variants the
# engine loads, whether each is already measured on the current public
# corpus, and what a run would fetch and score. Downloads nothing. The bench
# cache is `<app-support>/dictate-bench/` (on macOS,
# `~/Library/Application Support/forge/dictate-bench/`).
#
# Ignored by CI, like `just bench` and the `dictate-sweep*` recipes: it reads
# the live config and a copy of the store and makes no network call (it
# installs the bundled public corpus under the bench cache and only formats
# the URLs a run would fetch).
#
# Dry-run the speaking-loop sweep: print the live speaking variant and what a run would fetch.
voice-sweep-dry:
    RUSTFLAGS="-D warnings" cargo nextest run -p forge-dictate-bench --test voice_sweep --run-ignored all --no-capture -E 'test(=voice_sweep_discovery)'

# The speaking-loop sweep: fetches each Kokoro ONNX variant the engine loads
# that is not yet measured on the current public corpus into the bench cache
# under `voice/` (on macOS,
# `~/Library/Application Support/forge/dictate-bench/voice/`), verifies its
# declared sha256, installs the bundled public corpus under the bench cache
# and benches the speaking loop over it against the live dictation pair.
# Writes `voice-results.json` in the same bench cache, keyed by variant and
# corpus digest; a variant already measured on the current corpus is kept,
# not re-run. Nothing writes the live store or the models directory, and
# nothing switches a role.
#
# Ignored by CI, like `just bench` and the `dictate-sweep*` recipes: it needs
# the live speaking install, the network and the bench cache.
#
# Bench the unmeasured Kokoro speaking variants over the public corpus and write voice-results.json.
voice-sweep:
    RUSTFLAGS="-D warnings" cargo nextest run -p forge-dictate-bench --test voice_sweep --run-ignored all --no-capture -E 'test(=voice_sweep)'

# Mutation-test the client with Stryker: break each line the tests claim to
# cover and see whether anything fails. `vitest` reports what ran and never
# whether a passing assertion discriminates, so this is the client's only
# instrument for a test that passes for the wrong reason.
#
# Not part of `check`, and deliberately a recipe rather than a CI job: a run
# is minutes and belongs to whoever asks for it, not to every push.
#
# The target set is the client's logic modules, listed in
# `client/stryker.conf.json`; a run reports a score per file and lists every
# mutant that survived, which is a list of assertions that look like they test
# something and do not. Mutating the Svelte components is out on purpose: a
# full render per mutant finds much less than it costs. `src/wire/limits.ts` is
# out because it cannot earn a place in a run that scores files: it is one
# numeric literal, Stryker has no mutator for one, and a run against it prints
# an n/a row with "Ran NaN tests per mutant" that reads as a clean module.
#
# This drives Stryker's `command` runner rather than the vitest runner, and
# the reason is worth keeping: the vitest runner filters a mutant's tests by a
# name it joins with a space, where vitest 5 matches its " > " joined full
# test name, so every nested test is skipped and every covered mutant reports
# Survived. Fixes for it exist upstream (#6214, #6220) but are unreleased, and
# the command runner has no such filter. Its numbers were checked against a
# hand-patched runner on this client: `src/composer/meter.ts` 100%,
# `src/chat/report.ts` 68%.
#
# The command runs `./node_modules/.bin/vitest related`, reading its file list
# from the `mutate` array at run time, so a module in that array is scored
# against its own tests with no second list to keep in step, and a target that
# is not in the set is refused rather than scored against tests that never
# import it. A named target also exports `STRYKER_MUTATE`, which replaces that
# list; without it Stryker would mutate only the target while the command kept
# running every test related to the whole set, once per mutant. `related` is
# kept because only the tests that import a mutated module run, which is what
# makes a campaign affordable - not because of the sandbox: the thirteen test
# files that read outside the client tree (crates/, docs/) resolve the
# checkout through `src/repo.ts`.
#
# A named target reaches Stryker through `client/scripts/mutate.sh`, and that
# indirection is the fix for #3245: npm appends the `run` arguments to the END
# of the script line, so the inline `stryker run; ...; exit $rc` this recipe
# used to call handed `--mutate <target>` to `exit` and Stryker mutated the
# whole configured set. A script of its own receives them as positional
# parameters.
#
# Cost is about twelve seconds a mutant end to end on this machine - the
# 53-mutant `src/chat/report.ts` campaign took 10m37s, and most of each mutant's
# time is the vitest start - so its campaign is ten minutes and the whole
# 17,042-mutant set is days. Run it per module, not per handover. A run is
# bounded at both levels: `concurrency` in
# `stryker.conf.json` caps Stryker's workers at four, and the command pins each
# worker's vitest fleet with `--maxWorkers=2`, so a run holds the box to about
# twelve test processes rather than the ~60 the defaults allow - this machine
# is used while a campaign runs.
#
# The sandbox is `client/.stryker-tmp/sandbox-*/`; a successful run deletes it
# and a crashed one leaves it. `.gitignore`, `.prettierignore` and
# `eslint.config.js` ignore it, and `vite.config.ts` excludes it from test
# collection, so a leftover cannot redden `just check`.
#
# The sandbox symlinks `node_modules` back to the real install, so Vite's file
# guard refused the `?url` icon assets the Files tree globs out of
# `material-icon-theme`: thirteen mount and page suites failed at import in
# the initial run and Stryker aborted (#3246). `vite.config.ts` allows that
# package's `icons/` directory in test mode only - the ids read nothing else
# outside the sandbox, and the dev server and the bundle keep Vite's own
# allow list.
#
# Usage: `just mutate` for the configured set, or `just mutate src/chat/units.ts`
# for one module from the set.
mutate target="":
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z {{quote(target)}} ]; then
        npm --prefix client run mutate
    else
        node -e "const { mutate } = require('./client/stryker.conf.json'); if (!mutate.includes(process.argv[1])) { console.error('just mutate: ' + process.argv[1] + ' is not in stryker.conf.json, so its own tests would not run; add it to the mutate set first'); process.exit(1); }" {{quote(target)}}
        STRYKER_MUTATE={{quote(target)}} npm --prefix client run mutate -- --mutate {{quote(target)}}
    fi

# The opt-in live engine parity matrix: the same session shape and env on
# `claude` and on the certified `claude-headless` port, diffed field by
# field. A differing field fails naming both values.
#
# The argument filters by check suffix (`init_frame`, `context_usage`,
# `usage_and_cost`, `model_resolution`, `streaming_shapes`,
# `control_protocol`, `hooks`, `permission`); no argument runs the matrix.
# A name that matches no check fails rather than reporting a clean run.
#
# `-P capture` is nextest's capture profile: a spawn plus a model round
# legitimately outlasts the default 30s x 4 kill. `--no-fail-fast` is the
# point of a matrix - every check reports even when an earlier one diverges.
# `--success-output=immediate` is why a PASS verdict is visible at all: nextest
# swallows a passing test's output by default, and the verdict line is the run's
# record of which checks agreed.
#
# Live parity matrix against the certified claude-headless port (burns tokens).
engine-parity *check:
    cargo nextest run -p forge-test-harness --run-ignored only --no-fail-fast \
        --no-tests=fail --success-output=immediate -P capture engine_parity_{{check}}

# Reference-vs-reference control for the parity matrix: every check runs twice
# on `claude`, and a field that differs between the two captures is operator
# noise (cache warmth, model sampling, the invoking config) rather than a port
# finding. Run it before treating a matrix red as the port's.
engine-parity-control *check:
    FORGE_PARITY_CONTROL=1 cargo nextest run -p forge-test-harness --run-ignored only \
        --no-fail-fast --no-tests=fail --success-output=immediate -P capture engine_parity_{{check}}

# Mirrors CI's published build (`--document-private-items` included),
# so a private item's doc warning fails here, not only in the docs job.
# `RUSTDOCFLAGS=-D warnings` denies rustdoc lints (broken links,
# private intra-doc links, etc.); `RUSTFLAGS=-D warnings` mirrors
# CI's workflow-level env so the underlying compile that `cargo doc`
# drives is also strict (#257).
#
# Build docs with warnings as errors.
doc:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env)"
    RUSTDOCFLAGS="-D warnings" RUSTFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --document-private-items
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# Deliberately not part of `check`: the only errors it finds are ones
# dev cannot see (`cfg(debug_assertions)`, and anything reachable only
# through `debug_assert!`), and a second full compile is too slow for
# the inner loop. `release` gates on it instead, which is where the
# ordering actually bites.
#
# `--all-features` does NOT stand in for the shipped configuration - it
# turns `test-helpers` on, which `scripts/install.sh` leaves off. That
# is `check-feature-configs`.
#
# Compile the workspace in release. Mirrors CI's `cargo check --release`.
check-release:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env)"
    RUSTFLAGS="-D warnings" cargo check --release --workspace --all-targets --all-features
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# The shell's own rustfmt check. client/src-tauri is a workspace root of its
# own, so neither `fmt-check` above nor CI's root `cargo fmt --check` reaches
# its crate, and its formatting drifts silently until someone runs one there.
#
# A red is fixed with `just fmt`.
client-tauri-fmt:
    cargo fmt --manifest-path client/src-tauri/Cargo.toml --check

# The client's four steps, cheapest first, so a red never means two things at
# once. They are inside the gate rather than beside it: the client's build,
# typecheck and tests used to be a CI job alone, and a gate that does not run
# reports what a gate that passes does.
#
# A Rust-only change pays them too, roughly half a minute on a gate that
# already runs for minutes.
client-deps:
    @"{{justfile_directory()}}/scripts/client_deps.sh"

# The install the release recipes build against: `npm ci` unconditionally, so
# the bundle is always built from the lockfile. The mtime key above can read a
# stale tree as current - a failed build's own writes bump the directory - and
# a release must not fail late or ship wrong on that.
client-release-deps:
    npm --prefix client ci

client-format: client-deps
    npm --prefix client run format:check -- --cache --cache-location node_modules/.cache/prettier --cache-strategy=content

client-lint: client-deps
    npm --prefix client run lint -- --cache --cache-location node_modules/.cache/eslint --cache-strategy=content

# The markup tsc never reads, then the TypeScript tree.
client-typecheck: client-deps
    npm --prefix client run typecheck:markup
    npm --prefix client run typecheck -- --incremental --tsBuildInfoFile node_modules/.cache/tsc.tsbuildinfo

client-test: client-deps
    @"{{justfile_directory()}}/scripts/run_client_test.sh"

# The shell crate's clippy, warnings denied. The crate is a workspace root of
# its own, so `just clippy`'s two invocations never reach it; this step holds
# it to the workspace's own set instead.
#
# **The workspace set, mirrored**: `client/src-tauri/Cargo.toml` carries the
# `[lints]` tables and their exemptions, and the `clippy.toml` beside it
# repeats the root settings the crate would otherwise not inherit. The FFI
# modules, the tauri command modules and the cfg-gated async carry scoped
# `#![allow]`s with their reasons in those files. One invocation, with
# `--all-targets`: the crate's tests are targets of its own crate.
#
# Lint the shell crate.
client-tauri-clippy:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env shell)"
    RUSTFLAGS="-D warnings" cargo clippy --manifest-path client/src-tauri/Cargo.toml --all-targets --all-features -- -D warnings
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# The shell crate's own tests: the crate is its own workspace root, so the
# workspace's `test-all` never reaches them, and this is the step that puts
# them in the gate. `client-tauri-check` runs them beside the build.
#
# The case needing the machine's real microphone is `#[ignore]`d, so a gate
# run touches no audio hardware.
#
# `RUSTFLAGS=-D warnings` mirrors CI's workflow-level env, as `test-all` does:
# without it the test-target compile is less strict here than there.
#
# Run the shell crate's tests.
#
# `--all-features` turns on `look-driver`, so the look-only driver module
# compiles on macOS under the test target; the shipping bundle never builds
# it.
client-tauri-test:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env shell)"
    RUSTFLAGS="-D warnings" cargo nextest run --manifest-path client/src-tauri/Cargo.toml --all-features
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# Compile the desktop shell in the configuration that ships. This is the routine
# gate for anything under client/src-tauri/, and it is quiet.
#
# `--no-bundle` is what makes it quiet, and the CLI build is what makes it mean
# anything: the CLI is what turns off the `dev` cfg, and a `dev` build never
# resolves `frontendDist` at all. The profile is not the switch - `cargo build`
# and `cargo build --release` both exit 0 with `client/dist` deleted and neither
# binary carries an asset path, while this one does, so the embedded assets are
# the thing to check. It also runs `beforeBuildCommand` and validates the
# identifier. What it does NOT cover is the bundle itself: see
# `client-tauri-bundle`, and do not fold it back in here.
#
# `--locked` stops it rewriting the tracked `Cargo.lock` on a manifest edit.
#
# `--ci` is passed explicitly because the CLI reads `CI` from the environment as
# this same boolean flag, and a `CI` holding anything but `true` or `false` -
# `0` is the common one, and forge's own sessions carry it - is rejected before
# the build starts.
#
# Its tests and clippy ride `check` (`client-tauri-test` and
# `client-tauri-clippy`); this build does not. The webview compile is minutes
# and forge runs every thread in its own worktree, so it would charge each
# Rust-only change for a crate it never touched. A cost choice rather than an
# impossibility.
client-tauri-check:
    npm --prefix client run tauri -- build --no-bundle --ci -- --locked
    # The tests run AFTER the build: `--locked` up there is what catches a
    # manifest edit rewriting the tracked `Cargo.lock`, and an ungated nextest
    # run first would rewrite it out from under that check.
    "{{just_executable()}}" --justfile "{{justfile()}}" client-tauri-test

# Build the shell's bundles: `forge.app` and the dmg, under
# client/src-tauri/target/release/bundle. `client-tauri-check` covers no
# bundle at all and `client-release` covers the app alone, so this is the one
# that covers the dmg - run it deliberately when the icon or the dmg's own
# layout changes.
#
# The dmg step mounts the image and runs AppleScript to lay the mounted volume
# out, so it opens a Finder window and takes focus for a few seconds.
#
client-tauri-bundle:
    #!/usr/bin/env bash
    set -euo pipefail

    # The updater key, as `client-release` reads it: the bundle target emits
    # the update tarball and cannot sign one without this.
    up="$HOME/.tauri/forge-updater.properties"
    export TAURI_SIGNING_PRIVATE_KEY=$(sed -n 's/^keyFile=//p' "$up" 2>/dev/null || true)
    export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=$(sed -n 's/^keyPassword=//p' "$up" 2>/dev/null || true)
    if [ -z "$TAURI_SIGNING_PRIVATE_KEY" ] || [ -z "$TAURI_SIGNING_PRIVATE_KEY_PASSWORD" ]; then
        echo "[ERROR] the updater signing key is not set up - mint it once:" >&2
        echo "        npm run tauri -- signer generate -w ~/.tauri/forge-updater.key" >&2
        echo "        then write ~/.tauri/forge-updater.properties with keyFile and keyPassword" >&2
        echo "        (client/README.md, The client's own update)" >&2
        exit 1
    fi

    npm --prefix client run tauri -- build --ci -- --locked

    # **The client carries the viewer, not the engine.** The server ships CEF
    # and the driver; an app bundle that picked either up would double the
    # download and start a second, unmanaged browser. Fail the bundle rather
    # than let a dependency slip one in.
    app="client/src-tauri/target/release/bundle/macos/forge.app"
    if [ ! -d "$app" ]; then
        echo "[ERROR] the build produced no app bundle at $app" >&2
        exit 1
    fi
    carried=$(find "$app" \( -iname '*libnode*' -o -iname '*playwright*' \
        -o -iname '*Chromium Embedded Framework*' -o -iname '*cef*' \) -print -quit)
    if [ -n "$carried" ]; then
        echo "[ERROR] the client bundle carries the browser stack: $carried" >&2
        exit 1
    fi
    echo "[OK] client bundle: the viewer only, no browser stack"


# The android target's own warnings check: the shell crate compiled for
# aarch64-linux-android with warnings denied. **It is the only thing that
# catches desktop-only code going dead there** - a `#[cfg(desktop)]` helper
# whose only caller is gated compiles fine everywhere else this repo
# builds, dies under `-D dead-code` here, and no other check or CI job
# compiles this target (measured: a desktop-only helper whose sole caller
# was gated reached a review exactly that way). Cheap enough to gate: measured about
# a second warm and 14 s into a fresh target dir, so `just check` runs it
# beside the other client steps. **CI runs no such step yet**: the NDK this
# build needs refuses non-macOS hosts, so an ubuntu job cannot pass it
# and the CI side is filed as #1959 rather than patched here.
client-android-warnings:
    #!/usr/bin/env bash
    set -euo pipefail
    rustup target add aarch64-linux-android
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env shell)"
    RUSTFLAGS="-D warnings" cargo check --manifest-path client/src-tauri/Cargo.toml --target aarch64-linux-android
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# The Android half's own gate. The shell crate is its own workspace root
# and the Kotlin lives in the Gradle project; the WARNINGS half of the
# target now rides `just check` (`client-android-warnings`), while the
# Kotlin compile and its unit tests - which need the SDK and a JDK - stay
# here, so they are compiled only when this runs. A device and the release
# keystore are not needed.
client-android-check: client-android-warnings
    #!/usr/bin/env bash
    set -euo pipefail

    sdk=""
    for candidate in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}" "$HOME/Library/Android/sdk" /opt/homebrew/share/android-commandlinetools; do
        [ -n "$candidate" ] || continue
        if [ -d "$candidate/platforms" ] || [ -d "$candidate/ndk" ]; then
            sdk="$candidate"
            break
        fi
    done
    if [ -z "$sdk" ]; then
        echo "[ERROR] no Android SDK found - set ANDROID_HOME, or install one (client/README.md, The Android target)" >&2
        exit 1
    fi
    if ! command -v java >/dev/null 2>&1; then
        echo "[ERROR] no java on PATH - the Kotlin compile needs a JDK 17 or newer" >&2
        exit 1
    fi
    export ANDROID_HOME="$sdk"

    # The gradle glue (tauri.settings.gradle, app/tauri.build.gradle.kts,
    # .tauri/) is gitignored and only the CLI writes it, so a fresh clone has
    # none of it and gradle alone dies at settings evaluation. The CLI's own
    # build generates it (and compiles the Kotlin and the Rust); the unit
    # tests then run alone, because a build success prints no test count.
    npm --prefix client run tauri -- android build --debug --apk --ci --target aarch64
    # Universal is the variant `--target aarch64` builds (the release APK too).
    (cd client/src-tauri/gen/android && ./gradlew --console=plain :app:testUniversalDebugUnitTest)

# Bundle the client as an app and install it over /Applications/forge.app.
# It does not bump anything, so it can be re-run after a failed build -
# while no source has changed since the tag, which is what records the
# tree being shipped.
#
# `--bundles app` overrides the config's `bundle.targets`, so the dmg target -
# the one that mounts the image and opens a Finder window - is never invoked.
#
# A client already running from that bundle is quit first - a graceful SIGTERM
# and a bounded wait - and refused rather than replaced if the quit does not
# take: overwriting the bundle a live process is executing out of is the one
# way this fails quietly. The check is on the bundle's own executable, so a
# client running from a checkout's target dir does not block a release - it
# goes on executing the image it started from, which this neither disturbs nor
# updates.
#
# The version is read back off the built app rather than assumed, because a
# stale bundle from an earlier build installs exactly as quietly as a fresh one.
#
# Install the client: app-only bundle, the running client quit first, swapped in.
#
# The install is refreshed first (`client-release-deps`), unconditionally:
# the bundle is built from the lockfile, never from whatever `node_modules`
# the checkout happens to hold. The browser belongs to the server now, so a
# client release carries no engine and no driver stack.
client-release version: sync-main client-release-deps
    #!/usr/bin/env bash
    set -euo pipefail

    app=/Applications/forge.app
    built=client/src-tauri/target/release/bundle/macos/forge.app

    quit_or_refuse() {
        if ! ./scripts/quit-running-client.sh "$app"; then
            echo "        then run: just client-release {{version}}" >&2
            exit 1
        fi
    }

    # Before the build as well as before the swap: the build is minutes, and a
    # client started inside that window would be replaced just as quietly.
    quit_or_refuse

    # The update tarball and its signature from any earlier build, removed so
    # what the read-back below finds was produced by THIS build: a stale pair
    # satisfies an existence check exactly as well as a fresh one.
    rm -f client/src-tauri/target/release/bundle/macos/forge.app.tar.gz \
        client/src-tauri/target/release/bundle/macos/forge.app.tar.gz.sig

    # `createUpdaterArtifacts` signs the app bundle's update tarball, so the
    # release key is required here the way the Android half requires its
    # keystore. Both halves of the keypair live outside the repo
    # (`client/README.md`, The client's own update); losing them ends updates
    # for every installed client.
    up="$HOME/.tauri/forge-updater.properties"
    export TAURI_SIGNING_PRIVATE_KEY=$(sed -n 's/^keyFile=//p' "$up" 2>/dev/null || true)
    export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=$(sed -n 's/^keyPassword=//p' "$up" 2>/dev/null || true)
    if [ -z "$TAURI_SIGNING_PRIVATE_KEY" ] || [ -z "$TAURI_SIGNING_PRIVATE_KEY_PASSWORD" ]; then
        echo "[ERROR] the updater signing key is not set up - mint it once:" >&2
        echo "        npm run tauri -- signer generate -w ~/.tauri/forge-updater.key" >&2
        echo "        then write ~/.tauri/forge-updater.properties with keyFile and keyPassword" >&2
        echo "        (client/README.md, The client's own update)" >&2
        exit 1
    fi

    # **The bundle's code identity is what keeps macOS privacy grants across
    # updates.** An ad-hoc build gets a new cdhash every time, so macOS treats
    # each install as a different app and every Full Disk Access grant has to
    # be given again - which is what kept asking the maintainer after updates. Tauri
    # signs the bundle when APPLE_SIGNING_IDENTITY is set, and notarises when
    # APPLE_ID, APPLE_PASSWORD and APPLE_TEAM_ID are set beside it.
    if [ -z "${APPLE_SIGNING_IDENTITY:-}" ]; then
        # `|| true`: a locked keychain must not take the release down on an
        # optional probe under `set -e`.
        APPLE_SIGNING_IDENTITY=$(security find-identity -v -p codesigning 2>/dev/null \
            | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -1 || true)
    fi
    notarise=0
    if [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
        # **Exported only when non-empty.** Tauri reads a set-but-empty
        # variable as a real identity and runs `codesign -s ""`, which fails;
        # the ad-hoc fallback needs the variable genuinely unset.
        export APPLE_SIGNING_IDENTITY
        echo "[OK] signing the client with $APPLE_SIGNING_IDENTITY"

        # **The keychain entitlements need a matching provisioning profile.**
        # The application identifier and keychain access group are only
        # honoured when a Developer ID profile carrying the same team and
        # application identifier is embedded beside them. The profile is
        # minted in the Developer portal and lives outside the repo
        # (`client/README.md`, the keychain profile). Fail rather than skip,
        # the way the updater key and the Android keystore do.
        profile="${FORGE_PROVISION_PROFILE:-$HOME/.tauri/forge.provisionprofile}"
        if [ ! -f "$profile" ]; then
            echo "[ERROR] the provisioning profile is not set up: $profile" >&2
            echo "        mint a Developer ID profile for dev.vedhavyas.forge in the" >&2
            echo "        Developer portal and save it there, or name it with" >&2
            echo "        FORGE_PROVISION_PROFILE (client/README.md, the keychain profile)" >&2
            exit 1
        fi

        # **The credential is checked before the build**, so a missing one
        # stops the release before it spends the build; the same script makes
        # the real submission after the re-sign. It reads APPLE_ID,
        # APPLE_PASSWORD and APPLE_TEAM_ID from the environment or
        # ~/.tauri/forge-notary.properties, and takes the team id from the
        # profile when the file names none.
        ./scripts/notarize_client.sh --check "$profile"
        notarise=1
    else
        # A stray credential in the environment must not turn Tauri's own
        # notarisation on over an unsigned build.
        unset APPLE_SIGNING_IDENTITY APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID
        # Tauri 2.12 skips signing when no identity is set, so the build is
        # unsigned, not ad-hoc signed. The entitlement check fails on an
        # unsigned bundle (fail-closed, the way #3029 shipped it), so a release
        # without an identity stops at the entitlement gate after the build
        # rather than shipping a dormant gate.
        echo "[WARN] no Developer ID identity on this machine: the client stays unsigned" >&2
    fi

    build_args=(--bundles app --ci)
    if [ "$notarise" = 1 ]; then
        # **Tauri's own notarisation submits the pre-re-sign bundle**, whose
        # ticket names a signature the embed and re-sign below replace.
        # `--skip-stapling` also stops the build waiting on that submission;
        # the final signature is submitted after the re-sign.
        build_args+=(--skip-stapling)
    fi
    npm --prefix client run tauri -- build "${build_args[@]}" -- --locked

    if [ ! -e "$built" ]; then
        echo "[ERROR] the build produced no app bundle at $built" >&2
        exit 1
    fi

    if [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
        # **Embed the profile and sign again.** Tauri signs the app with the
        # entitlements file but cannot embed a provisioning profile. With the
        # pair present and no profile, AMFI rejects the exec or strips the
        # pair; the keychain is not reached. The profile goes in first so the
        # signature seals it, then the app is signed again with the same
        # entitlements, hardened runtime and a secure timestamp.
        ditto "$profile" "$built/Contents/embedded.provisionprofile"
        codesign --force --options runtime --timestamp \
            --entitlements client/src-tauri/entitlements.plist \
            --sign "$APPLE_SIGNING_IDENTITY" "$built"
        # The seal is read back before the tarball is packed from the bundle:
        # the re-sign is what covers the embedded profile, so a broken seal
        # must stop the release here rather than at the first launch.
        codesign --verify --deep --strict "$built"

        # **The final signature is what gets notarised.** Tauri notarised
        # inside `bundle_project` when the credential was in the environment,
        # but the profile embed and re-sign above produced a different
        # signature, so that ticket names an app this recipe no longer has.
        # Submit this signature, staple the accepted ticket to the bundle and
        # let Gatekeeper read it back before anything is packed from it.
        ./scripts/notarize_client.sh "$built"

        # **The updater tarball must carry the re-signed, stapled app.**
        # Tauri creates the tarball during the build, before the profile is
        # embedded, the app signed again and the ticket stapled, so the
        # build's pair carries an app without the profile and with the
        # pre-re-sign signature. Regenerate the tarball from the re-signed
        # bundle and sign it with the updater key, replacing the build's
        # pair. A desktop auto-update installs this tarball, so a stale one
        # would land a gate-dormant app while a fresh install works.
        #
        # The signer reads the key by path: in CLI 2.12
        # `TAURI_SIGNING_PRIVATE_KEY` is the literal base64 key, not a path, so
        # the path form goes through `--private-key-path`. The path does not
        # expand `~`, so a leading `~/` is replaced with `$HOME` first. The
        # tarball argument is absolute because `npm --prefix client run` runs
        # with `client/` as its cwd.
        #
        # **The env variable must be absent for this call.** clap reads
        # `TAURI_SIGNING_PRIVATE_KEY` as `--private-key` and refuses it beside
        # `--private-key-path` (exit 2), which would abort the release after
        # the build, the embed and the re-sign. The password stays exported.
        key_file=$(sed -n 's/^keyFile=//p' "$up" 2>/dev/null || true)
        case "$key_file" in
            "~/"*) key_file="$HOME/${key_file#\~/}" ;;
        esac
        bundle_dir="$(cd "$(dirname "$built")" && pwd)"
        tarball="$bundle_dir/forge.app.tar.gz"
        rm -f "$tarball" "$tarball.sig"
        # **No AppleDouble members.** macOS tar stores extended attributes
        # (the real app's Info.plist carries com.apple.provenance) as `._`
        # members and writes them first; tauri-plugin-updater extracts each
        # entry with its first path component skipped, so a leading
        # `._forge.app` yields an empty path, unpacks onto the temp dir itself
        # and every desktop update fails. COPYFILE_DISABLE skips the AppleDouble
        # member (the extended attributes still ride the pax headers), giving
        # the same 9-member layout Tauri's own tarball has.
        COPYFILE_DISABLE=1 tar -czf "$tarball" -C "$bundle_dir" forge.app
        env -u TAURI_SIGNING_PRIVATE_KEY \
            npm --prefix client run tauri -- signer sign --app-version "{{version}}" \
                --private-key-path "$key_file" "$tarball"
    fi

    got=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$built/Contents/Info.plist")
    if [ "$got" != "{{version}}" ]; then
        echo "[ERROR] the built client is version $got, expected {{version}}" >&2
        exit 1
    fi

    # **The hardened runtime silences the microphone without the entitlement,
    # and the block is silent.** v1.2.18 shipped signed with no entitlements:
    # the device opened, the client believed it was delivering, and every take
    # landed empty. The signature itself is read back, not the config's intent,
    # so a build that lost the entitlements file cannot ship quietly.
    ./scripts/check_client_entitlements.py "$built"

    # The CLI signs with whatever key the environment names and only warns
    # when it is not the pinned one, so the pair is read back here - before
    # anything is swapped in - the way the Android half reads its signer back.
    ./scripts/check_updater_signature.py . {{version}}

    # Staged beside the target, and the old bundle moved aside rather than
    # deleted, so a failed copy leaves the installed client untouched and the
    # old bundle stays recoverable until the new one is in place. Between the
    # two renames nothing sits at $app for an instant; closing that would mean
    # leaving shell (a rename cannot replace a non-empty directory), and a
    # launch landing in it fails loudly rather than quietly, so it stays named.
    rm -rf "$app.new"
    # A run killed between the renames leaves the only install at $app.old;
    # deleting it here would destroy the client before the new copy exists.
    if [ ! -e "$app" ] && [ -e "$app.old" ]; then
        echo "[WARN] no client at $app; a previous swap left one at $app.old" >&2
    fi
    ditto "$built" "$app.new"

    # Again here, after the copy, so what follows the check is the two renames
    # and not the copy.
    quit_or_refuse

    # A stale aside is cleared before the move-aside: with it in place the
    # rename would land inside it, fail on the occupied path, and abort before
    # the cleanup that removes it. A run killed between the swap and the
    # cleanup is what leaves one populated, wedging every later release on
    # that same abort, and the `[ -e "$app" ]` guard keeps this clearing from
    # deleting an aside that holds the only install.
    if [ -e "$app" ]; then
        rm -rf "$app.old"
        mv "$app" "$app.old"
    fi
    # A failed copy never reaches here - `set -e` stops the recipe at the
    # ditto above. This branch is the rename, and it names what is on disk
    # rather than assuming a previous client exists.
    if ! mv "$app.new" "$app"; then
        if [ -e "$app.old" ]; then
            echo "[ERROR] the swap failed; the previous client is at $app.old" >&2
        else
            echo "[ERROR] the swap failed; nothing is installed at $app" >&2
        fi
        exit 1
    fi
    rm -rf "$app.old"
    echo "[OK] installed the client: $app is version $got"

# The second half of a client release, and runnable on its own so a release
# that failed after the desktop swap can retry just this one, the way
# `client-release` retries alone.
#
# Signed with the release keystore the README documents
# (~/.android/forge-release.keystore, read through the gitignored
# gen/android/app/key.properties; neither is in the repo). The phone carries the
# debug-signed build from the target's first pass, so its first release-signed
# install takes one uninstall; after that it upgrades in place.
#
# The toolchain is RESOLVED rather than required: a fresh login shell on this
# machine exports none of ANDROID_HOME / NDK_HOME / JAVA_HOME, and the CLI's
# own fallback lands on an empty ~/Library/Android/sdk (which the CLI creates
# while looking), so the recipe finds what is installed and hands the CLI the
# one variable it needs. It fails rather than skipping: an APK that never
# built must not read as a released half.
#
# What the build produced is read back, not assumed - the version off the
# APK, its ABIs and its signer against the keystore - because a stale APK
# installs exactly as quietly as a fresh one; and the tree must still be
# clean afterwards, so a Cargo.lock rewrite cannot ride out of a release.
#
# Build and stage the Android release APK.
client-android-release version: sync-main client-release-deps
    #!/usr/bin/env bash
    set -euo pipefail

    # An SDK the CLI can use: one with platforms or an NDK inside it. The
    # empty ~/Library/Android/sdk the CLI creates while looking must not count.
    sdk=""
    for candidate in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}" "$HOME/Library/Android/sdk" /opt/homebrew/share/android-commandlinetools; do
        [ -n "$candidate" ] || continue
        if [ -d "$candidate/platforms" ] || [ -d "$candidate/ndk" ]; then
            sdk="$candidate"
            break
        fi
    done
    if [ -z "$sdk" ]; then
        echo "[ERROR] no Android SDK found - set ANDROID_HOME, or install one (client/README.md, The Android target)" >&2
        exit 1
    fi

    # The CLI finds the NDK inside the SDK itself on this machine (verified);
    # NDK_HOME wins when it is set, since that is what the CLI honours first.
    #
    # Every read below ends `|| true` so a failure reaches its guard's
    # message instead of a bare exit under `set -e`.
    ndk="${NDK_HOME:-$(find "$sdk/ndk" -maxdepth 1 -mindepth 1 -type d 2>/dev/null | sort -V | tail -1 || true)}"
    if [ -z "$ndk" ]; then
        echo "[ERROR] no Android NDK under $sdk/ndk - install one (client/README.md, The Android target)" >&2
        exit 1
    fi

    # Gradle takes java from PATH when JAVA_HOME is unset, which is the case
    # in a fresh shell here; it only has to exist.
    if ! command -v java >/dev/null 2>&1; then
        echo "[ERROR] no java on PATH - the Android build needs a JDK 17 or newer (client/README.md, The Android target)" >&2
        exit 1
    fi

    keystore="$HOME/.android/forge-release.keystore"
    keyprops=client/src-tauri/gen/android/app/key.properties
    if [ ! -e "$keystore" ] || [ ! -e "$keyprops" ]; then
        echo "[ERROR] the release keystore is not set up - mint it once, then write $keyprops:" >&2
        echo "        keytool -genkeypair -v -keystore $keystore -alias forge \\" >&2
        echo "          -keyalg RSA -keysize 4096 -validity 10000 -dname \"CN=forge release\"" >&2
        echo "        with storeFile, storePassword, keyAlias and keyPassword (client/README.md has the file)" >&2
        exit 1
    fi

    # Existence is not enough: a field missing from the file mislabels the
    # failure as a missing APK later, so each is required by name.
    keyfile=$(sed -n 's/^storeFile=//p' "$keyprops" || true)
    password=$(sed -n 's/^storePassword=//p' "$keyprops" || true)
    keyalias=$(sed -n 's/^keyAlias=//p' "$keyprops" || true)
    keypassword=$(sed -n 's/^keyPassword=//p' "$keyprops" || true)
    missing=""
    [ -n "$keyfile" ] || missing="$missing storeFile"
    [ -n "$password" ] || missing="$missing storePassword"
    [ -n "$keyalias" ] || missing="$missing keyAlias"
    [ -n "$keypassword" ] || missing="$missing keyPassword"
    if [ -n "$missing" ]; then
        echo "[ERROR] $keyprops is missing:$missing (client/README.md has the file)" >&2
        exit 1
    fi

    # A keystore readable past its owner is worth one line, not a refusal.
    # GNU stat first (the common case on this machine's PATH), BSD second.
    mode=$(stat -c '%a' "$keystore" 2>/dev/null || stat -f '%Lp' "$keystore" 2>/dev/null || true)
    if [ "$mode" != "600" ]; then
        echo "[WARN] $keystore is readable beyond its owner - chmod 600 it" >&2
    fi

    echo "[INFO] android release: SDK $sdk, NDK $ndk, java $(command -v java)"
    export ANDROID_HOME="$sdk"

    # What the build may not do is CHANGE the tree - a Cargo.lock or gen/
    # rewrite riding out of a release. The state itself is compared before and
    # after rather than against clean, so a standalone retry works from
    # whatever the working tree holds; a tree that was already dirty is the
    # caller's to own, and a dirty-then-reverted path compares equal and
    # passes, both by design.
    before=$(git status --porcelain || true)
    npm --prefix client run tauri -- android build --apk --ci --target aarch64

    built=client/src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk
    if [ ! -e "$built" ]; then
        echo "[ERROR] the build produced no APK at $built" >&2
        exit 1
    fi

    aapt2=$(find "$sdk/build-tools" -maxdepth 2 -name aapt2 -type f 2>/dev/null | sort -V | tail -1 || true)
    apksigner=$(find "$sdk/build-tools" -maxdepth 2 -name apksigner -type f 2>/dev/null | sort -V | tail -1 || true)
    if [ -z "$aapt2" ] || [ -z "$apksigner" ]; then
        echo "[ERROR] no aapt2/apksigner under $sdk/build-tools - the SDK is incomplete" >&2
        exit 1
    fi

    got=$("$aapt2" dump badging "$built" | sed -n "s/^package:.*versionName='\([^']*\)'.*/\1/p" || true)
    if [ "$got" != "{{version}}" ]; then
        echo "[ERROR] the built APK is version $got, expected {{version}}" >&2
        exit 1
    fi

    # The whole field, not its first token: a multi-ABI APK lists several and
    # a first-token read would stage it under the arm64 name.
    abi=$("$aapt2" dump badging "$built" | sed -n 's/^native-code: //p' | tr -d "'" || true)
    if [ "$abi" != "arm64-v8a" ]; then
        echo "[ERROR] the built APK's native code is '$abi', expected arm64-v8a" >&2
        exit 1
    fi

    # **What the APK packs, not just that it built.** The phone is a viewer:
    # the browser and its driver live on the server now, so the APK must
    # carry neither the vendored driver tree nor a libnode. A 516MB APK once
    # shipped with every other check green (2026-10-08), which is why the
    # readback asserts the shape here, every release.
    packed=$(unzip -l "$built" | awk '{print $4}')
    if echo "$packed" | grep -qE '^assets/browser-stack/'; then
        echo "[ERROR] the APK packs the old client-side driver tree:" >&2
        echo "$packed" | grep -E '^assets/browser-stack/' | head -5 >&2
        exit 1
    fi
    # The ABI's directory sits between `lib/` and the file, so the pattern has
    # to allow one path segment: `lib/arm64-v8a/libnode.so` is what a packed
    # driver actually looked like.
    if echo "$packed" | grep -qE 'lib/([^/]+/)?lib(node|nodehost)'; then
        echo "[ERROR] the APK carries a libnode:" >&2
        echo "$packed" | grep -E 'lib/([^/]+/)?lib(node|nodehost)' | head -5 >&2
        exit 1
    fi

    # keytool prints the digest upper-case with colons and apksigner lower-case
    # without, so both sides are normalised before they are compared; keytool's
    # own diagnostics land on stdout and the sed drops them, so the guard below
    # is what tells a reader what to fix. The password rides argv here, which
    # the threat model allows: one trusted user on their own machine.
    want=$(keytool -list -v -keystore "$keystore" -alias "$keyalias" -storepass "$password" 2>/dev/null | sed -n 's/.*SHA256: //p' | head -1 | tr -d ':' | tr 'A-Z' 'a-z' || true)
    if [ -z "$want" ]; then
        echo "[ERROR] the release keystore could not be read - check key.properties' alias and password" >&2
        exit 1
    fi
    signed=$("$apksigner" verify --print-certs "$built" | sed -n 's/^Signer #1 certificate SHA-256 digest: //p' | head -1 | tr -d ':' | tr 'A-Z' 'a-z' || true)
    if [ "$signed" != "$want" ]; then
        echo "[ERROR] the APK is not signed by the release keystore (signer ${signed:-none}, expected $want)" >&2
        exit 1
    fi

    if [ "$(git status --porcelain)" != "$before" ]; then
        echo "[ERROR] the Android build changed the tree - commit or undo before releasing" >&2
        git status --short >&2
        exit 1
    fi

    out=client/src-tauri/target/release/bundle/android
    mkdir -p "$out"
    cp "$built" "$out/forge-{{version}}-arm64.apk"
    echo "[OK] staged the Android release: $out/forge-{{version}}-arm64.apk (arm64, release-signed)"

# The third staged half: the web build the hub image serves. Its contents sit
# at the archive's root, so the image's puller extracts it straight into the
# volume it serves from, and the manifest's sha256 is what the puller trusts.
#
# Fails rather than skipping when the build produced no dist: a release whose
# manifest names a web archive that was never built is a web image that
# cannot update.
#
# Stage the web release archive.
client-web-release version: sync-main client-release-deps
    #!/usr/bin/env bash
    set -euo pipefail

    npm --prefix client run build
    python3 scripts/check_client_wasm.py client/dist

    dist=client/dist
    if [ ! -e "$dist/index.html" ]; then
        echo "[ERROR] the web build produced no dist at $dist" >&2
        exit 1
    fi

    out=client/src-tauri/target/release/bundle
    mkdir -p "$out"
    tar -C "$dist" -czf "$out/forge-web-{{version}}.tar.gz" .
    echo "[OK] staged the web release: $out/forge-web-{{version}}.tar.gz"

# The web image's own gate. Neither `just check` nor the cargo jobs reach any
# of it: the scripts run inside the image, and the image workflow builds and
# exercises it on a pull request that touches client/docker. This is the same
# scripts for a local run - the poller test wants jq, curl and python3, and
# the image half wants docker, so a machine without a daemon is told what did
# not run rather than being told a pass.
#
# Run the web image's checks.
web-image-check:
    #!/usr/bin/env bash
    set -euo pipefail

    ./client/docker/test_poller.sh
    ./client/docker/test_entrypoint.sh

    if ! docker info > /dev/null 2>&1; then
        echo "[WARN] no docker daemon - the image build and its serving test did not run" >&2
        exit 0
    fi
    npm --prefix client run build
    docker build -f client/docker/Dockerfile -t forge-web client
    ./client/docker/test_serving.sh forge-web

# Run the app: the debug webview over the Vite dev server, with a frontend edit
# reloading into the open window. Nothing is installed and no disk image is
# produced - `client-tauri-check` is the one that builds what ships.
#
# No `--ci`, unlike that check: `tauri dev` has no such flag, so the `0` forge's
# own sessions put in `CI` is never read.
#
# Run the app without installing it or building a bundle.
client-dev:
    npm --prefix client run tauri -- dev

# Build the client and serve it where a reviewer's browser can land.
#
# The front end had no equivalent of the Rust side's one command: its strongest
# check is "serve the page and drive it", and that is the step that varies per
# reviewer - two of one day's four front-end reviews could not reach a page at
# all. This is that step, written down once, and it prints the URL because a
# recipe that serves without saying where has moved the guessing, not removed
# it: guessing an address is how a healthy page read as unreachable.
#
# The address is the machine's WireGuard interface, resolved rather than
# hardcoded, and several utun addresses fail rather than pick one - picking
# wrong is the same silence as not printing the URL.
#
# `vite preview` serves the built bundle, so the dev server's stale module
# graph cannot arise, which is the other way a page reads as empty. The
# compositing check it prints covers the first: a virtualised list draws
# nothing until it has been measured, and a display producing no frames never
# measures it.
client-preview:
    #!/usr/bin/env bash
    set -euo pipefail

    addrs=$(/sbin/ifconfig | awk '/^[a-z]/ { iface = $1 } iface ~ /^utun/ && $1 == "inet" { print $2 }')
    case "$addrs" in
        '')
            echo '[ERROR] no utun interface carries an address - is WireGuard up?' >&2
            exit 1
            ;;
        *$'\n'*)
            echo "[ERROR] more than one utun address, so none is chosen: $addrs" >&2
            exit 1
            ;;
    esac

    port=4173
    # Refused rather than raced. This matches a listener on ANY interface, so
    # a loopback-only server refuses a port that would not have blocked the
    # bind to the WireGuard address; the message names the address it found,
    # which is more use than loosening the check.
    if lsof -nP -iTCP:"$port" -sTCP:LISTEN >/dev/null 2>&1; then
        holder=$(lsof -nP -iTCP:"$port" -sTCP:LISTEN | awk 'NR == 2 { print $1" (pid "$2") on "$9 }')
        echo "[ERROR] port $port is already held by $holder - stop that server, or free the port" >&2
        exit 1
    fi

    npm --prefix client run build

    log=$(mktemp "${TMPDIR:-/tmp}/client-preview.XXXXXX")
    npm --prefix client run preview -- --host "$addrs" --port "$port" --strictPort >"$log" 2>&1 &
    preview=$!
    trap 'kill "$preview" 2>/dev/null || true; rm -f "$log"' EXIT INT TERM

    # The URL is printed only once vite itself reports the bind, and its own
    # line is the one artefact nothing else can counterfeit. Neither cheaper
    # signal survives: the PID here is npm's, which outlives a vite that
    # failed to bind, and a port that answers says only that SOMETHING is
    # listening - which is how a server started in the build window got
    # announced by this recipe. Vite's banner is coloured even to a pipe, so
    # the escapes come off before the match.
    ready=''
    for _ in $(seq 60); do
        plain=$(sed $'s/\033\\[[0-9;]*m//g' "$log")
        case "$plain" in
            *"http://$addrs:$port/"*) ready=yes; break ;;
        esac
        kill -0 "$preview" 2>/dev/null || break
        sleep 0.25
    done
    cat "$log"
    if [ -z "$ready" ]; then
        echo "[ERROR] vite never reported a bind on http://$addrs:$port/ - see above" >&2
        wait "$preview" || true
        exit 1
    fi

    echo
    echo "[OK] the built client is served at http://$addrs:$port/"
    echo '     A production bundle, not the dev server, so there is no module graph'
    echo '     to go stale: a page that looks empty is not a stale reload. Open a'
    echo '     fresh tab and re-check before reading anything as broken.'
    echo
    echo '     Then ask whether the page is compositing. A display producing no'
    echo '     frames draws nothing, and a virtualised list stays empty until a'
    echo '     frame measures it. The line below is one expression: pass it to'
    echo '     browser_evaluate as it stands, or in the console wrap it as'
    echo '     `await (...)()` - on its own it evaluates to the function. It'
    echo '     answers with frames: 5 when the page is drawing; hidden, or 0'
    echo '     frames, means it is not.'
    echo
    echo "() => new Promise(d => { let n = 0, t0 = performance.now(), stop = setTimeout(() => d({ hidden: document.hidden, frames: n, note: 'fewer than 5 frames in 1s' }), 1000); const tick = () => { if (++n === 5) { clearTimeout(stop); d({ hidden: document.hidden, frames: n, ms: Math.round(performance.now() - t0) }); } else requestAnimationFrame(tick); }; requestAnimationFrame(tick); })"

    wait "$preview"

# Compiles the two server configurations nothing else builds. The
# install one compiles what `scripts/install.sh` does - the `forge`
# bin, release, the test-only features off, `--locked` - so production
# code reaching a `#[cfg(feature = "test-helpers")]` constructor fails
# here instead of at the next `just install`. The `testing` one is that
# feature by itself: only the dev-dependency self-ref ever turns it on,
# and that turns `test-helpers` on alongside, so a `testing` feature
# that fails to enable what its own gated code needs goes unnoticed.
#
# `--all-features` covers neither: it turns every feature on regardless,
# so it never exercises which configuration enables what - the install
# build leaving `test-helpers` off, or `testing` having to forward it.
#
# Neither this recipe nor `check-release` boots a CEF host, so neither
# collides with a gate's live suite.
check-feature-configs:
    #!/usr/bin/env bash
    set -euo pipefail
    eval "$("{{justfile_directory()}}/scripts/check_cache.sh" shell-env)"
    RUSTFLAGS="-D warnings" cargo check --locked --release -p forge-server --bin forge
    # The host executable `install.sh` builds on its own, in the configuration
    # the server's build never reaches.
    RUSTFLAGS="-D warnings" cargo check --locked --release -p forge-browser --bin forge-browser
    RUSTFLAGS="-D warnings" cargo check --locked -p forge-server --features testing
    "{{justfile_directory()}}/scripts/check_cache.sh" promote "${CARGO_TARGET_DIR:-}"

# The gate's steps, in the order a verdict reports them, and the four
# independent groups `check` runs concurrently. Every step belongs to
# exactly one group; `check` refuses to start if the two disagree.
check_steps := "fmt-check unicode-punct-check rename-sweep ui-word-count script-tests client-tauri-fmt client-format client-lint client-typecheck client-test client-tauri-clippy client-tauri-test client-android-warnings clippy test-all doctest doc"
check_groups := "fast|fmt-check unicode-punct-check rename-sweep ui-word-count script-tests;rust|clippy test-all doctest doc;client|client-format client-lint client-typecheck client-test;shell|client-tauri-fmt client-tauri-clippy client-tauri-test client-android-warnings"

# Full pre-commit / pre-PR verification loop, in four independent groups run
# concurrently: the fast checks, the Rust workspace, the client web steps
# and the shell crate's steps. `FORGE_CHECK_JOBS` caps how many run at once
# (default 4); a smaller machine sets it lower.
#
# A script rather than a recipe with these as dependencies, because a
# failing dependency aborts just before any recipe body runs, and the
# verdict is printed by the body. The orchestrator is
# `scripts/check_groups.sh`, so its parity guard, verdict and dead-worker
# handling are covered by `script-tests`.
#
# **Parallel groups cannot turn a red gate green.** Every group runs to its
# own first failure while the others keep going, each failing group's log
# tail is printed, and the verdict names the first failing step in
# `check_steps` order and the steps its group did not reach, or names a
# group that reported nothing. The exit status
# is the failing step's. A group that dies before writing its report is a
# failure, not a pass: the report file exists before its worker starts. A
# step list and group list that disagree are a refusal before anything
# runs: a step in no group would never run at all.
#
# The verdict line is the point. A caller piping this through `tail -N`
# reads the pipe's exit status, not this recipe's, so a red gate can read
# green; leaving the result on the last line means a truncated read still
# carries it. `[no-exit-message]` keeps just's own error line from landing
# after the verdict, and the EXIT trap covers an interrupted run, so the
# last line is a verdict on that path too. That line carries no exit
# status: bash's EXIT trap sees 0 for a signal death, where the process's
# real status is 128 plus the signal.
#
# Every run gets its own `target/check-logs/run.XXXXXX/` directory, printed
# as `logs: ...` before the verdict, so two runs in one checkout never
# delete each other's reports.
#
# The steps are re-invoked through just's own executable, not a bare
# `just`, which a caller who invoked it by absolute path does not have on
# PATH.
#
# The recipe takes NO machine-wide lock (removed 2026-11-29, the maintainer: "I don't
# want any machine-wide state lockups... make sure that they can run
# parallelly"). Two gates on one machine may run at once: the one collision the
# lock existed for - two runs booting CEF hosts into each other - is removed by
# `test-all` excluding the `cef-live` binaries locally, because CI's `client
# shell and browser host (macOS)` job runs them on a runner of its own. CI is
# the full gate for a PR; the local recipes are for a maintainer, and nobody
# queues on a lock to use them.
#
# The full gate, four groups at once; `FORGE_CHECK_JOBS` caps how many.
[no-exit-message]
check:
    #!/usr/bin/env bash
    set -uo pipefail

    root="$(cd "$(dirname "{{justfile()}}")" && pwd)"
    export CHECK_LOG_ROOT="$root/target/check-logs"
    exec "$root/scripts/check_groups.sh" \
        "{{just_executable()}}" "{{justfile()}}" \
        "{{check_steps}}" "{{check_groups}}"

# The same gate one step at a time, in `check_steps` order. `check` runs the
# four groups concurrently; this is the recipe for debugging a step or
# running on a machine that should not carry them together.
#
# It takes no lock; it may run beside another gate. The step loop is
# `scripts/check_serial.sh`.
#
# Fail-fast and exit-code preserving: the failing step's own status is what
# this recipe exits with, and the verdict names the failing step and the
# steps after it that it did not reach.
#
# The full gate one step at a time, for debugging.
[no-exit-message]
check-serial:
    #!/usr/bin/env bash
    set -uo pipefail

    root="$(cd "$(dirname "{{justfile()}}")" && pwd)"
    exec "$root/scripts/check_serial.sh" \
        "{{just_executable()}}" "{{justfile()}}" "{{check_steps}}" "check-serial"

# A fast slice of the gate for one review round, on the packages a change
# touches. Each named workspace crate gets its rustfmt check, both clippy
# feature sets and its own nextest run; `client` adds the client's format,
# lint, typecheck and test steps, and `client-tauri` adds the shell crate's
# rustfmt check, clippy and tests. The Unicode gate runs once either way.
#
# **Not the gate.** CI runs the full step set on the final head: this skips
# every crate the change did not name, the doctests and the rustdoc, and
# nothing here stands in for them.
#
#   just check-delta forge-gateway
#   just check-delta forge-workspace forge-primitives
#   just check-delta client
#   just check-delta client-tauri
#
# It takes no lock. A slice naming forge-browser boots real CEF hosts, and two
# such slices on one machine can collide - CI's `client shell and browser
# host (macOS)` job is where the browser live tests belong; locally, run a
# browser slice alone. The recipe is only the wrapper; the slice is
# `scripts/check_delta.sh`.
#
# Ends on `[OK] check-delta: ...` or `[ERROR] check-delta: <step> failed` as
# its last line.
#
# Delta gate for one review round; CI runs the full step set on the final head.
[no-exit-message]
check-delta *packages:
    #!/usr/bin/env bash
    set -uo pipefail

    root="$(cd "$(dirname "{{justfile()}}")" && pwd)"
    exec "$root/scripts/check_delta.sh" \
        "{{just_executable()}}" "{{justfile()}}" "{{packages}}" "check-delta"

# Deliberately not a bare `gh run watch`. Piping it masks the exit code
# AND truncates the log, losing both signals to one pipe - the failure
# this exists to prevent, which has bitten twice.
#
# The verdict line also lands in `target/ci-watch-verdict`, which is the
# path a scripted caller should read. stdout is not a channel this recipe
# controls: a caller piping it through `tail -N` cuts the verdict off the
# end, and across ten audited invocations that lost the verdict three
# times, more often than a swallowed exit code did.
#
# The verdict comes from `gh run view`, not from the watch's exit code.
# That code is not known to be wrong: measured against a finished run it
# is 1 for cancelled and 0 for success. Reading the run's own status is
# simply authoritative whatever the watch does, including exiting early
# without a verdict, which is why this stays correct even if the above
# turns out not to hold everywhere.
#
# headSha is checked before watching, so a superseded run fails in under
# a second instead of after a full test suite.
#
# The run is resolved by workflow, not by recency. A push fires both CI
# and docs, `--limit 1` returns whichever of the two the API happens to
# list first, and because both built the same sha the headSha check
# below waves the wrong one through - a real verdict for the wrong
# workflow.
#
# Watch CI to completion and report the real verdict; optional run id.
ci-watch run_id="":
    #!/usr/bin/env bash
    set -euo pipefail

    # Truncated up front, so the file never hands back a previous
    # invocation's verdict, and written on the paths that reach a
    # verdict. An abort before one exists leaves it empty, not stale.
    verdict_file="target/ci-watch-verdict"
    mkdir -p target
    : > "$verdict_file"
    record() { printf '%s\n' "$1" > "$verdict_file"; }

    branch=$(git rev-parse --abbrev-ref HEAD)
    want_sha=$(git rev-parse HEAD)

    run_id="{{run_id}}"
    if [ -z "$run_id" ]; then
        run_id=$(gh run list --branch "$branch" --workflow ci.yml --limit 1 \
            --json databaseId --jq '.[0].databaseId // empty')
    fi
    # The lookup cannot tell a run that is not registered yet from one that
    # will never exist, so the message says only what it knows.
    if [ -z "$run_id" ]; then
        line="[ERROR] no CI run found for branch $branch yet; GitHub may not have registered it - pass a run id if you just pushed"
        record "$line"; echo "$line" >&2
        exit 1
    fi

    # Before watching, not after: waiting out six minutes of nextest to be
    # told the run was never yours is the one case where waiting is
    # guaranteed pointless. Push, watch, push again and the id resolved
    # above is already the superseded one.
    head_sha=$(gh run view "$run_id" --json headSha --jq '.headSha')
    if [ "$head_sha" != "$want_sha" ]; then
        line="[ERROR] run $run_id built $head_sha, not local HEAD $want_sha"
        record "$line"; echo "$line" >&2
        exit 1
    fi

    log=$(mktemp "${TMPDIR:-/tmp}/ci-watch.XXXXXX")
    echo "[..] run $run_id on $branch, log: $log"
    gh run watch "$run_id" --exit-status > "$log" 2>&1 || true

    verdict=$(gh run view "$run_id" --json status,conclusion \
        --jq '"\(.status) \(.conclusion // "none")"')
    read -r status conclusion <<< "$verdict"

    if [ "$status" != "completed" ] || [ "$conclusion" != "success" ]; then
        line="[ERROR] run $run_id: status=$status conclusion=$conclusion"
        record "$line"; echo "$line" >&2
        tail -30 "$log" >&2
        exit 1
    fi

    rm -f "$log"
    line="[OK] run $run_id: success at $head_sha"
    record "$line"; echo "$line"

# Point the checkout at origin/main before anything is built from it.
#
# A release publishes whatever the tree holds, and every install recipe is one of its build steps. A
# checkout behind origin/main therefore builds yesterday's code while the artefacts carry today's
# version - measured on 2026-11-07, when five merged fixes were "installed" from the release commit
# because local main was five commits stale. This fast-forwards a clean main and refuses everything
# else; `release` already refuses a stale tree, and this is the same rule for the recipes it calls.
# The fetch inside require-main.sh uses the user's own ssh transport, so it
# takes the same agent-socket default the release ssh calls do: a shell with
# SSH_AUTH_SOCK unset still reaches an agent at ~/.ssh/agent.sock.
sync-main:
    @{{release_ssh_agent_guard}} ./scripts/require-main.sh

# Build forge from this checkout into ~/.cargo/bin/forge with its shared libraries beside it (release, then zsh completions).
install: sync-main
    ./scripts/install.sh

# Untrust forge's retired proxy CA and delete its key material (idempotent, one-shot).
remove-cert:
    ./scripts/remove-cert.sh

# Shared ssh transport for the release recipes (release-guards,
# release-push-guard, publish). -F /dev/null ignores the user's ssh config: a
# Host/HostName/ProxyCommand stanza there could redirect a release fetch,
# push or tag read past the git-config checks. What the release relies on is
# pinned explicitly instead: the known-hosts file host-key verification
# reads, strict checking, the two identities the push pair uses, bounded
# connects and keepalives, and BatchMode=yes so a passphrase, password or
# host-key prompt fails fast instead of waiting at a release step.
release_ssh_command := 'ssh -F /dev/null -o UserKnownHostsFile="$HOME/.ssh/known_hosts" -o GlobalKnownHostsFile=/etc/ssh/ssh_known_hosts -o StrictHostKeyChecking=yes -o IdentitiesOnly=yes -o IdentityFile="$HOME/.ssh/id_ed25519_github" -o IdentityFile="$HOME/.ssh/id_ed25519_github_mini" -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=2'

# Every release recipe's remote git call carries this environment:
# GIT_TERMINAL_PROMPT=0 disables git's own credential prompt and the
# release_ssh_command above pins the transport, so a credential or host-key
# prompt fails fast rather than waiting at a release step.
release_git_remote := "GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='" + release_ssh_command + "'"

# That ssh command ignores the user's ssh config's IdentityAgent too, so
# default SSH_AUTH_SOCK to $HOME/.ssh/agent.sock when the caller's shell
# carries none (unset or empty) and that socket exists; an explicit
# SSH_AUTH_SOCK always wins, and a missing socket leaves the shell's value
# alone. The identities are unlocked through the agent only: BatchMode=yes
# disables a tty passphrase prompt.
release_ssh_agent_guard := 'if [ -z "${SSH_AUTH_SOCK:-}" ] && [ -S "${HOME:-}/.ssh/agent.sock" ]; then export SSH_AUTH_SOCK="${HOME:-}/.ssh/agent.sock"; fi;'

# The maintainer's own act, start to finish: it pushes and publishes as well
# as builds. Requires cargo-edit (`cargo install cargo-edit`) for
# `cargo set-version`. Gates on check-release and check-feature-configs
# because the ordering is what turns a caught error into a public one:
# `cargo install` builds release, and it runs after this recipe has already
# tagged. The second is the one that predicts the install - `check-release`'s
# `--all-features` cannot, since it enables the test-only features the
# install build leaves off.
# Usage: `just release 0.17.0`
#
# One number names every half: this bumps the workspace and the client's own
# manifest to `version`, commits and tags them together, then installs the
# server binary, through `install`, installs the client, through
# `client-release`, and stages the Android APK and the web archive, through
# `client-android-release` and `client-web-release`. The push and the publish
# come last, because they are the only irreversible steps.
#
# The server install goes first, so the client's refusal - the one that
# names `just client-release` as its recovery - cannot leave the binary
# behind. The install is unconditional and fails rather than skipping: a
# build that cannot produce the binary aborts the recipe with the tag cut
# and no OK line, so the server cannot be left behind silently. Each half
# re-runs alone (`just install`, `just client-release <version>`,
# `just client-android-release <version>`, `just client-web-release
# <version>`), a release whose tag was cut but not yet pushed finishes with
# `just release-push-guard <version>` (the anchor-checked push, never a raw
# `git push`) and then `just publish <version>`; one whose tag was already
# pushed finishes with `just publish <version>` alone, and re-running
# `just release` refuses on the existing tag.
#
# The release's preconditions, as a dependency so they run before the long
# checks: a dirty tree, an off-main checkout, a stale local main or an
# existing tag refuses in seconds rather than after a release build.
release-guards version:
    @if ! cargo set-version --help >/dev/null 2>&1; then \
        echo "[ERROR] cargo set-version not available - run: cargo install cargo-edit" >&2; \
        exit 1; \
    fi
    @if [ -n "$(git status --porcelain)" ]; then \
        echo "[ERROR] working tree dirty - commit / stash before releasing" >&2; \
        exit 1; \
    fi
    @if [ "$(git rev-parse --abbrev-ref HEAD)" != "main" ]; then \
        echo "[ERROR] not on main - release tags should be cut from main" >&2; \
        exit 1; \
    fi
    # Bounded: a stalled connect must fail the guard rather than hang the
    # release, over either transport. The ssh half is the shared
    # release_ssh_command above: it ignores the user's ssh config
    # (`-F /dev/null`) and pins host-key checking, both identities and
    # BatchMode=yes, so a Host/HostName/ProxyCommand stanza cannot redirect
    # the fetch past every git-config check and a prompt fails fast.
    @{{release_ssh_agent_guard}} {{release_git_remote}} git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30 fetch --quiet origin main
    @if [ "$(git rev-parse HEAD)" != "$(git rev-parse origin/main)" ]; then \
        echo "[ERROR] local main is not origin/main - fast-forward before releasing (HEAD $(git rev-parse --short HEAD), origin/main $(git rev-parse --short origin/main))" >&2; \
        exit 1; \
    fi
    @if git rev-parse "v{{version}}" >/dev/null 2>&1; then \
        echo "[ERROR] tag v{{version}} already exists" >&2; \
        exit 1; \
    fi
    # The local tag check above sees a re-cut in this checkout; the remote
    # check sees a version already released from anywhere. Exit 2 is "no
    # matching ref" (the good case); 0 means the version is out; any other
    # exit is the read failing and is named as itself.
    @{{release_ssh_agent_guard}} rc=0; {{release_git_remote}} git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30 ls-remote --exit-code --tags origin "refs/tags/v{{version}}" >/dev/null 2>&1 || rc=$?; if [ "$rc" -eq 0 ]; then echo "[ERROR] tag v{{version}} is already on origin - the version is released; bump it" >&2; exit 1; fi; if [ "$rc" -ne 2 ]; then echo "[ERROR] the remote tag read failed (exit $rc); check the ssh agent holds the release identity" >&2; exit 1; fi
    # Pin this checkout's origin, HEAD and git config before anything else
    # touches it: every later compare reads from here, not from the writable
    # config or a repointed remote. The pin is
    # written by `release-pin` under `set -euo pipefail` at 0600 inside the
    # git dir. **What the URL layer buys, and what it does not:** it forces
    # a same-user attacker to hold a real push credential on the canonical
    # origin rather than redirecting the compare to a repository it
    # controls; a same-user process can still rewrite the pinned lines
    # outright, so the guarantee here is to catch a checkout move that does
    # not attack the pin. The pinned HEAD refuses a move between the two
    # stages. The pin is keyed lines: `head`, `config` (the
    # SHA-256 of the local git config), `merged` (the SHA-256 of the full
    # merged config view, so a transport or identity setting planted in the
    # global or system file refuses even under a key no check names), one
    # `url` per configured origin URL, and one `fetch` and `push` per
    # effective resolved destination. Every `url` and `push` line is
    # allowlisted later as a canonical spelling, and a pre-existing pushurl
    # is pinned like any other destination, so it neither fails nor hides a
    # rewrite. Its lifetime is one release: it survives through the
    # preflight anchor and the bump, tag and installs, `release-push-guard`
    # re-checks it at the push and removes it only after the push succeeds,
    # a pin left by an aborted release is overwritten by the next
    # release-guards, and a post-eval that finds none refuses to run.
    @"{{just_executable()}}" --justfile "{{justfile()}}" release-pin

# The pin release-guards writes and both release stages read. It runs under
# `set -euo pipefail`: a failed read refuses rather than writing a partial
# pin, and an empty url/fetch/push set refuses too - an empty push set would
# contribute no allowlist line and compare equal to an equally empty
# current set, silently switching the push protection off. The temp file is
# renamed into place so a reader never sees a half-written pin, and the
# config path comes from `git rev-parse --git-path config` so a release cut
# from a linked worktree pins the common dir's config rather than a path
# that does not exist.
release-pin:
    #!/usr/bin/env bash
    set -euo pipefail
    umask 077
    pin="$(git rev-parse --git-dir)/forge-release-origin.pin"
    head_now=$(git rev-parse HEAD)
    config_path=$(git rev-parse --git-path config)
    config_digest=$(shasum -a 256 "$config_path" | cut -d' ' -f1)
    merged_digest=$(git config --list --show-origin --null | shasum -a 256 | cut -d' ' -f1)
    # The transport overrides the anchor refuses are pinned as VALUES, not
    # refused outright: a proxy or sshCommand that was already set when the
    # release began is the maintainer's own configuration and passes, while
    # a planted change to it refuses by comparison.
    sshcommand=$(git config --get core.sshcommand || true)
    gitproxy=$(git config --get core.gitproxy || true)
    httpproxy=$(git config --get http.proxy || true)
    scoped_http=$(git config --get-regexp '^http\..*\.(proxy|sslverify|sslcainfo)$' || true)
    urls=$(git config --get-all remote.origin.url || true)
    fetch_set=$(git remote get-url --all origin 2>/dev/null || true)
    push_set=$(git remote get-url --push --all origin 2>/dev/null || true)
    if [ -z "$urls" ] || [ -z "$fetch_set" ] || [ -z "$push_set" ]; then
        echo "[ERROR] the checkout has no origin url, fetch or push destination to pin" >&2
        exit 1
    fi
    tmp="$pin.tmp.$$"
    trap 'rm -f "$tmp"' EXIT
    {
        echo "head $head_now"
        echo "config $config_digest"
        echo "merged $merged_digest"
        printf 'transport core.sshcommand %s\n' "${sshcommand:-<unset>}"
        printf 'transport core.gitproxy %s\n' "${gitproxy:-<unset>}"
        printf 'transport http.proxy %s\n' "${httpproxy:-<unset>}"
        if [ -n "$scoped_http" ]; then printf '%s\n' "$scoped_http" | sed 's/^/scoped /'; fi
        printf '%s\n' "$urls" | sed 's/^/url /'
        printf '%s\n' "$fetch_set" | sed 's/^/fetch /'
        printf '%s\n' "$push_set" | sed 's/^/push /'
    } > "$tmp"
    mv "$tmp" "$pin"
    trap - EXIT

# The destination anchor both release stages run. It parses the pin
# release-guards wrote, refuses the transport overrides a merged git config
# can plant, compares the local and merged config digests and the checkout's
# URL/fetch/push sets, and then applies ONE head relation for the stage:
#
# - `preflight` (before the bump): the tree is clean, the checkout is on
#   main, HEAD is the pinned head, and origin/main equals HEAD - the state
#   `release-guards` verified.
# - `push` (after the bump, at the irreversible step): HEAD is the commit
#   v<version> names, main is that commit too, and origin/main is still the
#   pinned head - so the commit the tag names is the one pushed, from the
#   base the preflight verified. The pre-bump HEAD is deliberately not
#   compared: after the bump commit it is history, and requiring it here
#   aborted every release after its tag and installs.
#
# Every pinned URL must be a canonical spelling, every head compare and
# local check runs before any remote is consulted, and the remote read is
# isolated from repository and user config.
release-anchor mode version:
    #!/usr/bin/env bash
    set -euo pipefail
    mode="{{mode}}"
    version="{{version}}"
    case "$mode" in
        preflight | push) ;;
        *)
            echo "[ERROR] release-anchor: unknown mode '$mode' (preflight or push)" >&2
            exit 1
            ;;
    esac
    pin="$(git rev-parse --git-dir)/forge-release-origin.pin"
    read_dir=""
    read_canonical=""
    trap 'if [ -n "$read_dir" ]; then rm -rf "$read_dir" || true; fi' EXIT
    if [ ! -s "$pin" ]; then
        echo "[ERROR] no pinned HEAD, config and origin from release-guards - run the guard stage first" >&2
        exit 1
    fi
    pinned_head=$(sed -n 's/^head //p' "$pin" | head -n 1)
    pinned_config=$(sed -n 's/^config //p' "$pin" | head -n 1)
    pinned_merged=$(sed -n 's/^merged //p' "$pin" | head -n 1)
    pinned_sshcommand=$(sed -n 's/^transport core.sshcommand //p' "$pin" | head -n 1)
    pinned_gitproxy=$(sed -n 's/^transport core.gitproxy //p' "$pin" | head -n 1)
    pinned_httpproxy=$(sed -n 's/^transport http.proxy //p' "$pin" | head -n 1)
    pinned_scoped=$(sed -n 's/^scoped //p' "$pin" | sort)
    pinned_urls=$(sed -n 's/^url //p' "$pin")
    pinned_fetch=$(sed -n 's/^fetch //p' "$pin")
    pinned_push=$(sed -n 's/^push //p' "$pin")
    if ! printf '%s' "$pinned_head" | grep -Eq '^[0-9a-f]{40}$'; then
        echo "[ERROR] the pinned HEAD line is not a commit id: $pinned_head" >&2
        exit 1
    fi
    if ! printf '%s' "$pinned_config" | grep -Eq '^[0-9a-f]{64}$'; then
        echo "[ERROR] the pinned config line is not a SHA-256: $pinned_config" >&2
        exit 1
    fi
    if ! printf '%s' "$pinned_merged" | grep -Eq '^[0-9a-f]{64}$'; then
        echo "[ERROR] the pinned merged-config line is not a SHA-256: $pinned_merged" >&2
        exit 1
    fi
    if [ -z "$pinned_sshcommand" ] || [ -z "$pinned_gitproxy" ] || [ -z "$pinned_httpproxy" ]; then
        echo "[ERROR] the pin carries no transport lines - re-run release-guards" >&2
        exit 1
    fi
    if [ -z "$pinned_urls" ] || [ -z "$pinned_fetch" ] || [ -z "$pinned_push" ]; then
        echo "[ERROR] the pin carries no origin url, fetch or push destination - re-run release-guards" >&2
        exit 1
    fi
    # Every pinned origin and push line must be one of the exact canonical
    # spellings, not a suffix match: an evil host path or a file:// or
    # ext:: URL must not pass, and a second URL is a push destination as
    # much as the first. The two sets are iterated on their own so no empty
    # set can hide behind the here-string's trailing-newline trim. This runs
    # before any remote is consulted.
    check_pinned_destination() {
        case "$1" in
            "https://github.com/busytools/forge" | "https://github.com/busytools/forge.git" | "git@github.com:busytools/forge" | "git@github.com:busytools/forge.git" | "ssh://git@github.com/busytools/forge" | "ssh://git@github.com/busytools/forge.git") ;;
            *)
                echo "[ERROR] the pinned origin is not this project's canonical remote: $1" >&2
                exit 1
                ;;
        esac
    }
    while IFS= read -r pinned_url; do check_pinned_destination "$pinned_url"; done <<< "$pinned_urls"
    while IFS= read -r pinned_url; do check_pinned_destination "$pinned_url"; done <<< "$pinned_push"
    if [ "$mode" = "preflight" ]; then
        if [ -n "$(git status --porcelain)" ]; then
            echo "[ERROR] working tree changed during the preflight - commit / restore before releasing" >&2
            exit 1
        fi
        if [ "$(git rev-parse --abbrev-ref HEAD)" != "main" ]; then
            echo "[ERROR] the checkout left main during the preflight - move it back before releasing" >&2
            exit 1
        fi
        current_head=$(git rev-parse HEAD)
        if [ "$current_head" != "$pinned_head" ]; then
            echo "[ERROR] HEAD moved since release-guards ($pinned_head -> $current_head) - inspect the checkout before releasing" >&2
            exit 1
        fi
        expected_remote="$current_head"
    else
        # The push stage runs after the bump commit, the tag and the
        # installs. It checks destination facts and the identity of the
        # release commit only: the pre-bump pin's head is the release
        # commit's PARENT, never HEAD, and applying the preflight's
        # HEAD == pinned check here aborted every release after its tag.
        if [ -n "$(git status --porcelain)" ]; then
            echo "[ERROR] working tree changed during the release - commit / restore before pushing" >&2
            exit 1
        fi
        if [ "$(git rev-parse --abbrev-ref HEAD)" != "main" ]; then
            echo "[ERROR] the checkout left main during the release - move it back before pushing" >&2
            exit 1
        fi
        tagged_head=$(git rev-parse "v{{version}}^{commit}")
        tagged_parent=$(git rev-parse "v{{version}}^{commit}^")
        current_head=$(git rev-parse HEAD)
        if [ "$current_head" != "$tagged_head" ]; then
            echo "[ERROR] HEAD is not the release tag's commit (v$version -> $tagged_head, HEAD $current_head) - refuse to push" >&2
            exit 1
        fi
        if [ "$(git rev-parse main)" != "$tagged_head" ]; then
            echo "[ERROR] the main branch is not the release tag's commit - refuse to push" >&2
            exit 1
        fi
        if [ "$pinned_head" != "$tagged_parent" ]; then
            echo "[ERROR] the pin's head is not the release commit's parent ($pinned_head vs $tagged_parent) - a stale pin; re-run release-guards" >&2
            exit 1
        fi
        expected_remote="$tagged_parent"
    fi
    # The checkout's own destination is part of the anchor. The local git
    # config's bytes are pinned as a digest, so any local rewrite refuses
    # here whatever key it used; the transport overrides that change no URL
    # - core.sshCommand, core.gitProxy, http.proxy, and any url-scoped
    # http.<url>.proxy or http.<url>.sslVerify, which plain
    # `git config --get http.proxy` does not see - are compared with the
    # VALUES pinned at guard time, so a pre-existing override the
    # maintainer already had passes while a planted or rewritten one
    # refuses; and the effective fetch and push destination sets are
    # compared with the ones pinned at guard time, so a mapping planted
    # during the preflight refuses even when the named keys are untouched. A
    # pre-existing pushurl passes only when it is a canonical spelling
    # (the allowlist above); a non-canonical one fails there by design.
    # The config path comes from `git rev-parse --git-path config` so a
    # linked worktree checks the common dir's config rather than a path
    # that does not exist.
    current_config=$(shasum -a 256 "$(git rev-parse --git-path config)" | cut -d' ' -f1)
    if [ "$current_config" != "$pinned_config" ]; then
        echo "[ERROR] the checkout's local git config changed since release-guards" >&2
        exit 1
    fi
    current_sshcommand=$(git config --get core.sshcommand || true)
    if [ "${current_sshcommand:-<unset>}" != "$pinned_sshcommand" ]; then
        echo "[ERROR] the checkout's merged git config core.sshCommand changed since release-guards; refusing to release" >&2
        exit 1
    fi
    current_gitproxy=$(git config --get core.gitproxy || true)
    if [ "${current_gitproxy:-<unset>}" != "$pinned_gitproxy" ]; then
        echo "[ERROR] the checkout's merged git config core.gitProxy changed since release-guards; refusing to release" >&2
        exit 1
    fi
    current_httpproxy=$(git config --get http.proxy || true)
    if [ "${current_httpproxy:-<unset>}" != "$pinned_httpproxy" ]; then
        echo "[ERROR] the checkout's merged git config http.proxy changed since release-guards; refusing to release" >&2
        exit 1
    fi
    current_scoped=$(git config --get-regexp '^http\..*\.(proxy|sslverify|sslcainfo)$' 2>/dev/null | sort || true)
    if [ "$current_scoped" != "$pinned_scoped" ]; then
        echo "[ERROR] the checkout's url-scoped http transport overrides changed since release-guards; refusing to release" >&2
        exit 1
    fi
    checkout_urls=$(git config --get-all remote.origin.url || true)
    if [ "$checkout_urls" != "$pinned_urls" ]; then
        echo "[ERROR] the checkout's origin URL changed since release-guards: $(printf '%s' "$checkout_urls" | tr '\n' ' ')" >&2
        exit 1
    fi
    current_fetch=$(git remote get-url --all origin 2>/dev/null || true)
    if [ "$current_fetch" != "$pinned_fetch" ]; then
        echo "[ERROR] the checkout's effective fetch URL changed since release-guards: $(printf '%s' "$current_fetch" | tr '\n' ' ')" >&2
        exit 1
    fi
    current_push=$(git remote get-url --push --all origin 2>/dev/null || true)
    if [ "$current_push" != "$pinned_push" ]; then
        echo "[ERROR] the checkout's effective push URL changed since release-guards: $(printf '%s' "$current_push" | tr '\n' ' ')" >&2
        exit 1
    fi
    # The catch-all for the merged view: every applied config file - system,
    # global, local - is digested, so a transport or identity setting
    # planted during the preflight refuses even under a key none of the checks
    # above names. Config that was already set at guard time passes here,
    # which is why the named refusals above still run: they catch a
    # pre-existing override the digest has legitimately pinned.
    current_merged=$(git config --list --show-origin --null | shasum -a 256 | cut -d' ' -f1)
    if [ "$current_merged" != "$pinned_merged" ]; then
        echo "[ERROR] the checkout's merged git config changed since release-guards; refusing to release" >&2
        exit 1
    fi
    # The remote read comes after the stage's head compare and every local
    # check: a moved checkout or a changed config is refused before any
    # remote is consulted. The allowlist above has proved
    # the pin names this repository, so the read uses the canonical https
    # spelling of the same public repository rather than the pin's own
    # spelling: no ssh identity is involved, so no user ssh config can
    # redirect it or lose the key. It runs in a fresh private directory with
    # no ancestor repository reachable (GIT_CEILING_DIRECTORIES), the user
    # and system configs disabled, GIT_TERMINAL_PROMPT=0 so a credential
    # surprise fails fast, and GIT_DIR pointed at /dev/null, which can never
    # be a repository, so a repository planted under the temp root - even
    # one at the old fixed GIT_DIR path, inserted between the sanity check
    # and the read - is never discovered. The check itself stays as the
    # sanity assertion.
    read_dir=$(mktemp -d "${TMPDIR:-/tmp}/forge-release-read.XXXXXX")
    # Canonicalise into its own variable: the trap keeps the mktemp path, so
    # a failed cd cannot leave an unremovable directory behind. A relative
    # or colon-bearing temp path would void the ceiling (git ignores
    # non-absolute entries and splits the list on ':'): refuse one that
    # still contains a colon.
    read_canonical=$(cd "$read_dir" && pwd -P)
    case "$read_canonical" in
        *:*)
            echo "[ERROR] the isolated remote read's path contains ':' ($read_canonical)" >&2
            exit 1
            ;;
    esac
    chmod 700 "$read_dir"
    if (
        cd "$read_canonical" &&
            GIT_CEILING_DIRECTORIES="$(dirname "$read_canonical")" git rev-parse --git-dir >/dev/null 2>&1
    ); then
        echo "[ERROR] the isolated remote read found a repository at $read_canonical" >&2
        exit 1
    fi
    remote_main=$(
        cd "$read_canonical" &&
            GIT_DIR=/dev/null GIT_CEILING_DIRECTORIES="$(dirname "$read_canonical")" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_TERMINAL_PROMPT=0 git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30 ls-remote "https://github.com/busytools/forge.git" refs/heads/main | cut -f1
    )
    if [ "$remote_main" != "$expected_remote" ]; then
        if [ "$mode" = "preflight" ]; then
            echo "[ERROR] origin/main is not HEAD at the preflight (origin $remote_main, HEAD $current_head) - fast-forward before releasing" >&2
        else
            echo "[ERROR] origin/main moved since release-guards (origin $remote_main, pinned $pinned_head) - move it back before pushing" >&2
        fi
        exit 1
    fi

# The pre-bump gate: the destination anchor in preflight mode, run as a
# dependency of `release` before the bump and tag. It is a dependency, so a
# checkout moved since the guard stops the release before the bump rather
# than after the tag.
release-post-eval:
    #!/usr/bin/env bash
    set -euo pipefail
    "{{just_executable()}}" --justfile "{{justfile()}}" release-anchor preflight ""

# The irreversible step, guarded twice over. The destination anchor runs
# here in push mode immediately before the push: the pin still names the
# base the preflight verified, and the stage asserts HEAD and main are the
# commit v<version> names, so the commit the tag names is the one pushed.
# The anchor is a child `just` process, so a rewrite between its last check
# and the push command that follows is not observed - that residual window
# is the same-user threat the pin's own comment concedes. The push itself
# runs under an ssh command that ignores the user's ssh config
# (`-F /dev/null`): a Host/HostName/ProxyCommand stanza there could
# redirect the push past every git-config check. What the release relies on
# is pinned explicitly - the known-hosts file host-key verification reads,
# strict checking, and the two identities the push pair uses - and
# BatchMode plus GIT_TERMINAL_PROMPT=0 make a credential or host-key
# prompt fail fast instead of waiting at the final step. --atomic delivers
# main and the tag together, the pin is removed only once the push
# succeeded, and this recipe is also the documented recovery for a release
# that failed after its tag, so that push runs the anchor too.
release-push-guard version:
    #!/usr/bin/env bash
    set -euo pipefail
    {{release_ssh_agent_guard}}
    "{{just_executable()}}" --justfile "{{justfile()}}" release-anchor push {{version}}
    if ! {{release_git_remote}} git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30 push --atomic --follow-tags origin main; then
        echo "[ERROR] the push failed; the anchor had passed, so this is the transport or the credential - check the ssh agent holds the release identity" >&2
        exit 1
    fi
    rm -f "$(git rev-parse --git-dir)/forge-release-origin.pin"

# Cut a release: bump, commit, tag, install, stage, push, publish.
release version: (release-guards version) check-release check-feature-configs release-post-eval
    cargo set-version --workspace {{version}}
    cargo set-version --manifest-path client/src-tauri/Cargo.toml {{version}}
    cargo update --workspace
    git add Cargo.toml Cargo.lock crates/*/Cargo.toml client/src-tauri/Cargo.toml client/src-tauri/Cargo.lock
    git commit -m "release v{{version}}"
    # Annotated (`-m`) so it works under `tag.gpgSign = true`, which
    # forces a signed tag - a bare `git tag <name>` errors with
    # "no tag message?" when signing is on.
    git tag -m "v{{version}}" "v{{version}}"
    "{{just_executable()}}" --justfile "{{justfile()}}" install
    "{{just_executable()}}" --justfile "{{justfile()}}" client-release {{version}}
    "{{just_executable()}}" --justfile "{{justfile()}}" client-android-release {{version}}
    "{{just_executable()}}" --justfile "{{justfile()}}" client-web-release {{version}}
    # The only irreversible steps, so they come last: everything above this
    # line can be re-run with the tree still at the tag. The push runs in
    # release-push-guard, which runs the destination anchor in push mode and
    # removes the pin only on success.
    "{{just_executable()}}" --justfile "{{justfile()}}" release-push-guard {{version}}
    "{{just_executable()}}" --justfile "{{justfile()}}" publish {{version}}
    @echo
    @echo "[OK] released v{{version}}: tagged and pushed, server binary installed, client installed at /Applications/forge.app, APK and web archive staged, and the release published with its five assets"

# Publish a tagged release: the assets the update path reads - the app tarball
# and its signature, the arm64 APK, the web archive, and latest.json.
#
# Requires the tag to be on origin AND reachable from origin/main after a
# bounded fetch: a tag on a commit the main line never got would describe a
# release nothing was built from. `gh release create` would otherwise make
# a tag at the default branch head, so a release could appear for a commit
# nothing was built from - these checks and `--verify-tag` are what stop
# that.
# The tag read separates the two ways it can fail: exit code 2 is "no
# matching ref" (push the tag with `just release-push-guard <version>`,
# which runs the destination anchor), while any other exit is the read
# itself failing - timeout, refused connection, authentication - reported
# with git's own error rather than as a missing tag. Run it alone to finish
# a release that failed after its tag was already pushed.
#
# The signature is re-read against the pinned key here as well as in
# `client-release`: the release is the last place a mismatched pair could
# still get out.
#
# Publish the release for a tag that is already on origin.
publish version:
    #!/usr/bin/env bash
    set -euo pipefail
    {{release_ssh_agent_guard}}

    tag_error=$(mktemp "${TMPDIR:-/tmp}/forge-publish-tag.XXXXXX")
    trap 'rm -f "$tag_error"' EXIT
    if {{release_git_remote}} git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30 ls-remote --exit-code --tags origin "refs/tags/v{{version}}" >/dev/null 2>"$tag_error"; then
        :
    else
        rc=$?
        if [ "$rc" -eq 2 ]; then
            echo "[ERROR] tag v{{version}} is not on origin - push it with:" >&2
            echo "        just release-push-guard {{version}}" >&2
        else
            echo "[ERROR] the tag read against origin failed (exit $rc; check the ssh agent holds the release identity):" >&2
            sed 's/^/        /' "$tag_error" >&2 || true
        fi
        exit 1
    fi

    # The tag existing is not enough: it must be reachable from origin/main,
    # or the release names a commit the main line never got. The tag object
    # was cut in this checkout, so a bounded fetch of main plus a local
    # ancestry check is enough.
    {{release_git_remote}} git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30 fetch --quiet origin main
    if ! git merge-base --is-ancestor "v{{version}}^{commit}" origin/main; then
        echo "[ERROR] the tag's commit is not reachable from origin/main - publish refuses" >&2
        exit 1
    fi

    # The tag on origin must name the same commit this checkout cut: a tag
    # pushed from elsewhere under the same version would otherwise publish
    # assets built from this tree beside a release pointing at another.
    # `^{}` is the peeled commit of the annotated tag; it must equal the
    # local tag's own commit.
    if ! remote_tag=$({{release_git_remote}} git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30 ls-remote origin "refs/tags/v{{version}}^{}" | cut -f1); then
        echo "[ERROR] the remote tag read failed; check the ssh agent holds the release identity" >&2
        exit 1
    fi
    if [ -z "$remote_tag" ]; then
        # A lightweight remote tag has no peeled `^{}` line; fall back to
        # the tag ref itself, which names the commit directly.
        if ! remote_tag=$({{release_git_remote}} git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30 ls-remote origin "refs/tags/v{{version}}" | cut -f1); then
            echo "[ERROR] the tag ref read failed; check the ssh agent holds the release identity" >&2
            exit 1
        fi
    fi
    local_tag=$(git rev-parse "v{{version}}^{commit}")
    if [ "$remote_tag" != "$local_tag" ]; then
        echo "[ERROR] the remote tag v{{version}} names $remote_tag, not this checkout's $local_tag - publish refuses" >&2
        exit 1
    fi

    ./scripts/check_client_entitlements.py \
        client/src-tauri/target/release/bundle/macos/forge.app
    ./scripts/check_updater_signature.py . {{version}}
    ./scripts/update_manifest.py . {{version}}

    bundle=client/src-tauri/target/release/bundle
    gh release create "v{{version}}" \
        --verify-tag \
        --title "v{{version}}" \
        --generate-notes \
        "$bundle/macos/forge.app.tar.gz" \
        "$bundle/macos/forge.app.tar.gz.sig" \
        "$bundle/android/forge-{{version}}-arm64.apk" \
        "$bundle/forge-web-{{version}}.tar.gz" \
        "$bundle/latest.json"
    echo "[OK] published v{{version}}: the app tarball, its signature, the APK, the web archive and latest.json"
