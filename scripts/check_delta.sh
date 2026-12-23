#!/usr/bin/env bash
# Run the fast review-round slice: fmt, the Unicode gate, both clippy feature
# sets and nextest for the named crates, plus the client's steps or the shell
# crate's when named.
#
# Usage: check_delta.sh <just> <justfile> <packages> [label]
#
# No machine-wide lock (removed 2026-11-29): local gates run in parallel. A
# slice that names forge-browser boots real CEF hosts, so run a browser slice
# alone locally; the browser live tests belong to CI's `client shell and
# browser host (macOS)` job.
#
# Ends on `[OK] check-delta: ...` or `[ERROR] check-delta: <step> failed` as
# its last line.

set -uo pipefail

just="$1"
justfile="$2"
read -ra packages <<< "$3" || true
label="${4:-check-delta}"
if [ "${#packages[@]}" -eq 0 ]; then
    echo "[ERROR] $label: name at least one crate, client or client-tauri" >&2
    exit 1
fi

cache_script="$(dirname "$justfile")/scripts/check_cache.sh"

# The cache is per cargo workspace: `client` touches no cargo workspace and
# seeds or promotes nothing; `client-tauri` uses the shell crate's target; any
# root crate uses the root target; a mixed list promotes both. The root env
# does not leak into the shell recipes, because `shell-env shell` ignores an
# inherited cache target from the other workspace.
need_root=0
need_shell=0
for package in "${packages[@]}"; do
    case "$package" in
        client) ;;
        client-tauri) need_shell=1 ;;
        *) need_root=1 ;;
    esac
done

if [ -x "$cache_script" ]; then
    if [ "$need_root" -eq 1 ]; then
        eval "$("$cache_script" shell-env)"
    elif [ "$need_shell" -eq 1 ]; then
        eval "$("$cache_script" shell-env shell)"
    fi
fi

verdict=""

on_exit() {
    if [ -z "$verdict" ]; then
        echo "[ERROR] $label: no verdict, the run ended early"
    fi
}
trap on_exit EXIT

run_just() {
    "$just" --justfile "$justfile" "$@"
}

# One failing step stops the run and its name lands on the last line, so a
# caller piping this through `tail` reads the verdict, not tail's status.
run_step() {
    local step="$1"
    shift
    echo "[..] $label: $step"
    local status=0
    "$@" || status=$?
    if [ "$status" -ne 0 ]; then
        verdict="[ERROR] $label: $step failed"
        echo "$verdict"
        exit "$status"
    fi
}

for package in "${packages[@]}"; do
    case "$package" in
        client) echo "[..] $label: client/ (format, lint, typecheck, test)" ;;
        client-tauri) echo "[..] $label: client/src-tauri/ (fmt, clippy, test)" ;;
        *) echo "[..] $label: $package (fmt, clippy, nextest)" ;;
    esac
done

for package in "${packages[@]}"; do
    case "$package" in
        client) ;;
        client-tauri) run_step "client-tauri-fmt" run_just client-tauri-fmt ;;
        *) run_step "fmt $package" cargo fmt -p "$package" --check ;;
    esac
done

run_step "unicode-punct-check" run_just unicode-punct-check

for package in "${packages[@]}"; do
    case "$package" in
        client)
            run_step "client-format" run_just client-format
            run_step "client-lint" run_just client-lint
            run_step "client-typecheck" run_just client-typecheck
            run_step "client-test" run_just client-test
            ;;
        client-tauri)
            run_step "client-tauri-clippy" run_just client-tauri-clippy
            run_step "client-tauri-test" run_just client-tauri-test
            ;;
        *)
            run_step "clippy $package" env RUSTFLAGS="-D warnings" cargo clippy -p "$package" --all-targets -- -D warnings
            run_step "clippy $package (all features)" env RUSTFLAGS="-D warnings" cargo clippy -p "$package" --all-targets --all-features -- -D warnings
            run_step "nextest $package" env RUSTFLAGS="-D warnings" cargo nextest run -p "$package" --all-features
            ;;
    esac
done

if [ -x "$cache_script" ]; then
    if [ "$need_root" -eq 1 ]; then
        "$cache_script" promote "${CARGO_TARGET_DIR:-}" root || true
    fi
    if [ "$need_shell" -eq 1 ]; then
        if [ "$need_root" -eq 1 ]; then
            shell_target=$("$cache_script" target-dir shell 2>/dev/null || true)
        else
            shell_target="${CARGO_TARGET_DIR:-}"
        fi
        "$cache_script" promote "$shell_target" shell || true
    fi
fi

verdict="[OK] $label: all green (${packages[*]})"
echo "$verdict"
