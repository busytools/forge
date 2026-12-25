#!/usr/bin/env bash
# Run the client vitest suite with an exact-input result gate; the justfile's
# client-test recipe runs this script.
#
# A green run is reused only while every input the suite can read is
# byte-identical: the whole working tree (content fingerprint), git HEAD
# (vite.config bakes the short sha into __FORGE_CLIENT_VERSION__), the
# node_modules deps marker and a manifest of its top-level entries, node/npm
# versions, platform and locale.
# Any change misses the gate and runs `npm --prefix client run test`, the
# exact command the recipe ran before. A red run is never recorded. The
# gate is off in CI and under FORGE_NO_CHECK_CACHE=1.
set -u

# The recipe's working directory decides the tree when it holds
# client/package.json (a just --working-directory fixture tests its own tree);
# otherwise fall back to this script's repo root.
here=$(cd "$(dirname "$0")" && pwd)
cwd=$PWD
if [ -f "$cwd/client/package.json" ]; then
  repo=$(git -C "$cwd" rev-parse --show-toplevel 2>/dev/null) || true
  [ -n "$repo" ] || repo=$cwd
else
  repo=$(cd "$here/.." && pwd)
fi
cd "$repo" || exit 2

ci_active() { [ "${GITHUB_ACTIONS:-}" = "true" ] || [ "${CI:-}" = "true" ]; }
gate_on() { ! ci_active && [ -z "${FORGE_NO_CHECK_CACHE:-}" ]; }
sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d' ' -f1
  else shasum -a 256 | cut -d' ' -f1; fi
}

if ! gate_on; then
  exec npm --prefix client run test
fi

# An unusable cache root, a failed fingerprint or a missing HEAD makes the
# key untrustworthy; fail closed and run the suite with no marker.
root=$("$here/check_cache.sh" ensure-root 2>/dev/null) || root=""
if [ -z "$root" ]; then
  exec npm --prefix client run test
fi
fp=$(cd "$repo" && "$here/check_cache.sh" fingerprint 2>/dev/null) || fp=""
head_sha=$(git -C "$repo" rev-parse HEAD 2>/dev/null) || head_sha=""
if [ -z "$fp" ] || [ -z "$head_sha" ]; then
  exec npm --prefix client run test
fi

deps_marker=absent
if [ -f "$repo/client/node_modules/.forge-deps-key" ]; then
  deps_marker=$(cat "$repo/client/node_modules/.forge-deps-key" 2>/dev/null || echo absent)
fi
nm_manifest=$(python3 - "$repo/client/node_modules" <<'PY'
import hashlib
import os
import sys

root = sys.argv[1]
if not os.path.isdir(root):
    print("absent")
else:
    # These are created by vitest/vite and the client format/lint/typecheck
    # caches, not install content; hashing them would miss the gate on every
    # second unchanged run.
    volatile = {b".vite", b".vite-temp", b".vitest-tmp", b".cache"}
    names = sorted(
        name for name in os.listdir(os.fsencode(root)) if name not in volatile
    )
    print(hashlib.sha256(b"\0".join(names)).hexdigest())
PY
) || nm_manifest=""
if [ -z "$nm_manifest" ]; then
  exec npm --prefix client run test
fi

key=$(
  {
    printf 'client-test-v1\n%s\n%s\n' "$fp" "$head_sha"
    printf 'deps=%s\nnm=%s\n' "$deps_marker" "$nm_manifest"
    printf 'node=%s npm=%s %s %s\n' "$(node --version 2>/dev/null)" "$(npm --version 2>/dev/null)" "$(uname -s)" "$(uname -m)"
    printf 'LANG=%s LC_ALL=%s TZ=%s\n' "${LANG:-}" "${LC_ALL:-}" "${TZ:-}"
    sha256 < "$repo/client/package-lock.json" 2>/dev/null || echo absent
  } | sha256
) || key=""
if [ -z "$key" ]; then
  exec npm --prefix client run test
fi
marker="$root/results/client-test/$key.ok"
if [ -f "$marker" ] && [ "$(cut -d' ' -f2 "$marker")" = "$key" ]; then
  echo "[OK] client-test: cached - exact inputs unchanged since $(cut -d' ' -f1 "$marker")"
  exit 0
fi
npm --prefix client run test
rc=$?
if [ "$rc" -eq 0 ]; then
  mkdir -p "$(dirname "$marker")" 2>/dev/null || true
  tmp="$marker.tmp.$$"
  if printf '%s %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$key" > "$tmp"; then
    mv "$tmp" "$marker" 2>/dev/null || rm -f "$tmp"
  fi
fi
exit "$rc"
