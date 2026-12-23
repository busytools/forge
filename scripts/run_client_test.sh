#!/usr/bin/env bash
# Run the client vitest suite with an exact-input result gate (used only if
# the client-test gate is approved).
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

# The repo is wherever this script lives (scripts/..); the recipe may be run
# from a just --working-directory fixture, so take the root from $0 and move
# there before npm resolves `--prefix client`.
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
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
    names = sorted(os.listdir(os.fsencode(root)))
    print(hashlib.sha256(b"\0".join(names)).hexdigest())
PY
) || nm_manifest="error"

key=$(
  {
    printf 'client-test-v1\n%s\n%s\n' \
      "$("$here/check_cache.sh" fingerprint 2>/dev/null)" \
      "$(git -C "$repo" rev-parse HEAD 2>/dev/null)"
    printf 'deps=%s\nnm=%s\n' "$deps_marker" "$nm_manifest"
    printf 'node=%s npm=%s %s %s\n' "$(node --version 2>/dev/null)" "$(npm --version 2>/dev/null)" "$(uname -s)" "$(uname -m)"
    printf 'LANG=%s LC_ALL=%s TZ=%s\n' "${LANG:-}" "${LC_ALL:-}" "${TZ:-}"
    sha256 < "$repo/client/package-lock.json" 2>/dev/null || echo absent
  } | sha256
)
root=$(cd "$repo" && "$here/check_cache.sh" root 2>/dev/null || true)
marker=""
[ -n "$root" ] && marker="$root/results/client-test/$key.ok"
if [ -n "$marker" ] && [ -f "$marker" ] && [ "$(cut -d' ' -f2 "$marker")" = "$key" ]; then
  echo "[OK] client-test: cached - exact inputs unchanged since $(cut -d' ' -f1 "$marker")"
  exit 0
fi
npm --prefix client run test
rc=$?
if [ "$rc" -eq 0 ] && [ -n "$marker" ]; then
  mkdir -p "$(dirname "$marker")" 2>/dev/null || true
  tmp="$marker.tmp.$$"
  if printf '%s %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$key" > "$tmp"; then
    mv "$tmp" "$marker" 2>/dev/null || rm -f "$tmp"
  fi
fi
exit "$rc"
