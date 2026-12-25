#!/usr/bin/env bash
# Run the scripts' own python test suites, in parallel, with an
# exact-input result gate.
#
# The gate reuses an all-pass result only while every input the suites
# depend on is byte-identical and the tools they invoke are the same
# versions: the files under scripts/**, justfile, Cargo.toml,
# rust-toolchain.toml, docs/book/ui-word-count.sh,
# crates/forge-env/src/git_command.rs and the two forge-browser sources the
# focus test reads (host.rs, client_application.rs), plus the resolved paths
# and versions of python3, node, git, bash, sh, just, cargo, rustc, cc and
# lsof, /bin/bash's version, uname, LANG, LC_ALL and TMPDIR. Any change to any
# of them misses the gate and runs the suites. A red run is never recorded.
# Under CI the gate is off and the suites run serially in list order, as
# before; FORGE_NO_CHECK_CACHE=1 forces a serial run on a developer machine.
#
# Usage: run_script_tests.sh <test-name>...   (names under scripts/<name>.py)
set -u

[ "$#" -gt 0 ] || { echo "run_script_tests.sh: name at least one suite" >&2; exit 2; }

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
cd "$repo" || exit 2
[ -d scripts ] && [ -f justfile ] || { echo "run_script_tests.sh: run from the repo root" >&2; exit 2; }
tests=("$@")

ci_active() { [ "${GITHUB_ACTIONS:-}" = "true" ] || [ "${CI:-}" = "true" ]; }
gate_on() { ! ci_active && [ -z "${FORGE_NO_CHECK_CACHE:-}" ]; }

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d' ' -f1
  else shasum -a 256 | cut -d' ' -f1; fi
}

tool_version() {
  local t="$1" p
  p=$(command -v "$t" 2>/dev/null || true)
  if [ -z "$p" ]; then
    printf 'absent\n'
    return 0
  fi
  if [ "$t" = "lsof" ]; then
    lsof -v 2>&1 | head -2 | tr '\n' ' '
    printf '\n'
  else
    "$t" --version 2>&1 | head -1
  fi
}

tool_fingerprint() {
  local t
  for t in python3 node git bash sh just cargo rustc cc lsof; do
    printf '%s=%s ' "$t" "$(command -v "$t" 2>/dev/null || echo absent)"
    tool_version "$t"
  done
  printf '/bin/bash='; /bin/bash --version 2>&1 | head -1
  printf 'uname=%s %s\nLANG=%s\nLC_ALL=%s\nTMPDIR=%s\n' \
    "$(uname -s)" "$(uname -m)" "${LANG:-}" "${LC_ALL:-}" "${TMPDIR:-}"
}

gate_key() {
  local fp
  fp=$(cd "$repo" && "$here/check_cache.sh" fingerprint -- \
    scripts justfile Cargo.toml rust-toolchain.toml docs/book/ui-word-count.sh \
    crates/forge-env/src/git_command.rs \
    crates/forge-browser/src/host.rs \
    crates/forge-browser/src/client_application.rs) || return 1
  [ -n "$fp" ] || return 1
  {
    printf 'script-tests-v1\n%s\n' "$fp"
    tool_fingerprint
    printf 'suites=%s\n' "$*"
  } | sha256
}

run_serial() {
  local t
  for t in "$@"; do
    python3 "scripts/$t.py" || { local rc=$?; echo "[ERROR] script-tests: $t failed"; return "$rc"; }
  done
}

POOL_PIDS=()
POOL_RC_DIR=""
pool_cleanup() {
  local p
  if [ "${#POOL_PIDS[@]}" -gt 0 ]; then
    for p in "${POOL_PIDS[@]}"; do
      kill "$p" 2>/dev/null || true
    done
    for p in "${POOL_PIDS[@]}"; do
      wait "$p" 2>/dev/null || true
    done
  fi
  POOL_PIDS=()
  if [ -n "${POOL_RC_DIR:-}" ]; then
    find "$POOL_RC_DIR" -depth -delete 2>/dev/null ||
      rm -rf "$POOL_RC_DIR" 2>/dev/null || true
    POOL_RC_DIR=""
  fi
}

run_pool() {
  local jobs="${FORGE_SCRIPT_TEST_JOBS:-4}" i=0 t rc_dir failed="" failed_rc=0 rc
  local names=() old_int old_term
  case "$jobs" in ''|*[!0-9]*) jobs=4 ;; esac
  [ "$jobs" -ge 1 ] || jobs=4
  rc_dir=$(mktemp -d "${TMPDIR:-/tmp}/script-tests.XXXXXX") || return 1
  old_int=$(trap -p INT)
  old_term=$(trap -p TERM)
  POOL_PIDS=()
  POOL_RC_DIR="$rc_dir"
  trap 'pool_cleanup; exit 130' INT
  trap 'pool_cleanup; exit 143' TERM
  for t in "$@"; do
    while [ "${#POOL_PIDS[@]}" -ge "$jobs" ]; do
      wait "${POOL_PIDS[0]}" 2>/dev/null || true
      POOL_PIDS=("${POOL_PIDS[@]:1}")
    done
    names+=("$t")
    (
      write_rc() {
        printf '%s' "$1" > "$rc_dir/$i.rc.tmp" 2>/dev/null &&
          mv -f "$rc_dir/$i.rc.tmp" "$rc_dir/$i.rc" 2>/dev/null && return 0
        printf '1' > "$rc_dir/$i.rc" 2>/dev/null || true
      }
      py=""
      trap 'write_rc 1' EXIT
      trap '[ -n "$py" ] && kill "$py" 2>/dev/null; exit 130' INT
      trap '[ -n "$py" ] && kill "$py" 2>/dev/null; exit 143' TERM
      # Background subshells in a non-interactive shell ignore SIGINT/SIGQUIT; restore the defaults so a suite that traps Ctrl-C (test_14) sees it.
      python3 -c 'import os, signal, sys; signal.signal(signal.SIGINT, signal.SIG_DFL); signal.signal(signal.SIGQUIT, signal.SIG_DFL); os.execvp(sys.argv[1], sys.argv[1:])' python3 "scripts/$t.py" > "$rc_dir/$i.log" 2>&1 &
      py=$!
      wait "$py"
      rc=$?
      trap - EXIT
      write_rc "$rc"
    ) &
    POOL_PIDS+=("$!")
    i=$((i + 1))
  done
  wait
  POOL_PIDS=()
  i=0
  for t in "${names[@]}"; do
    cat "$rc_dir/$i.log"
    rc=$(cat "$rc_dir/$i.rc" 2>/dev/null || echo 1)
    case "$rc" in ''|*[!0-9]*) rc=1 ;; esac
    if [ "$rc" -ne 0 ] && [ -z "$failed" ]; then failed="$t"; failed_rc="$rc"; fi
    i=$((i + 1))
  done
  find "$rc_dir" -depth -delete 2>/dev/null || rm -rf "$rc_dir" 2>/dev/null
  POOL_RC_DIR=""
  if [ -n "$old_int" ]; then eval "$old_int"; else trap - INT; fi
  if [ -n "$old_term" ]; then eval "$old_term"; else trap - TERM; fi
  if [ -n "$failed" ]; then
    echo "[ERROR] script-tests: $failed failed"
    return "$failed_rc"
  fi
  return 0
}

if ! gate_on; then
  run_serial "$@"; exit $?
fi

root=$(cd "$repo" && "$here/check_cache.sh" ensure-root 2>/dev/null) || root=""
if [ -z "$root" ]; then
  run_pool "$@"; exit $?
fi
key=$(gate_key "$@" 2>/dev/null || true)
marker=""
if [ -n "$key" ]; then
  marker="$root/results/script-tests/$key.ok"
  if [ -f "$marker" ] && [ "$(cut -d' ' -f2 "$marker")" = "$key" ]; then
    echo "[OK] script-tests: cached - exact inputs unchanged since $(cut -d' ' -f1 "$marker")"
    exit 0
  fi
fi

run_pool "$@"
rc=$?
if [ "$rc" -eq 0 ] && [ -n "$marker" ]; then
  mkdir -p "$(dirname "$marker")" 2>/dev/null || true
  tmp="$marker.tmp.$$"
  if printf '%s %s %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$key" "$*" > "$tmp"; then
    mv "$tmp" "$marker" 2>/dev/null || rm -f "$tmp"
  fi
fi
exit "$rc"
