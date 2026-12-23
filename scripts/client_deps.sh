#!/usr/bin/env bash
# Ensure client/node_modules is the install client/package-lock.json names.
#
# On a fresh worktree this clones a lockfile-keyed template of node_modules
# (APFS clone, ~3 s) when one exists; otherwise it runs the same
# `npm --prefix client ci` the recipe always ran, and promotes that install
# into the template for the next worktree. The deps key (package.json,
# package-lock.json, node/npm versions, OS/arch) is authoritative when the
# manifest pair exists: a missing or differing node_modules/.forge-deps-key
# reinstalls instead of keeping the tree on the lockfile mtime guard. CI
# (GITHUB_ACTIONS=true or CI=true) is unchanged: it keeps its own npm cache
# and runs `npm --prefix client ci` on the same mtime guard. Non-Darwin hosts
# keep the npm ci fallback (no template clone or promotion). A lock under the
# cache root serializes installs of one worktree; a second lock guards
# template promotion.
set -u

top=$(git rev-parse --show-toplevel 2>/dev/null) || top=$PWD
cd "$top" || exit 1
here=$(cd "$(dirname "$0")" && pwd)
lock=client/package-lock.json
major=client/package.json
mods=client/node_modules

ci_active() { [ "${GITHUB_ACTIONS:-}" = "true" ] || [ "${CI:-}" = "true" ]; }

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d' ' -f1
  else shasum -a 256 | cut -d' ' -f1; fi
}

LOCK_GRACE_SECONDS=5
file_mtime() {
  local out
  out=$(stat -c '%Y' "$1" 2>/dev/null) && { printf '%s\n' "$out"; return 0; }
  out=$(stat -f '%m' "$1" 2>/dev/null) && { printf '%s\n' "$out"; return 0; }
  return 1
}

lock_acquire() {
  local dir="$1" i=0 owner again mtime now moved stale_name
  while ! mkdir "$dir" 2>/dev/null; do
    if [ ! -d "$dir" ] || [ -L "$dir" ]; then return 1; fi
    owner=$(cat "$dir/pid" 2>/dev/null || true)
    if [ -n "$owner" ]; then
      if ! kill -0 "$owner" 2>/dev/null; then
        again=$(cat "$dir/pid" 2>/dev/null || true)
        if [ "$again" = "$owner" ]; then
          stale_name="$dir.stale.$$"
          if mv "$dir" "$stale_name" 2>/dev/null; then
            moved=$(cat "$stale_name/pid" 2>/dev/null || true)
            if [ "$moved" = "$owner" ]; then
              find "$stale_name" -depth -delete 2>/dev/null || true
              continue
            fi
            mv "$stale_name" "$dir" 2>/dev/null || true
          fi
        fi
      fi
    else
      mtime=$(file_mtime "$dir")
      now=$(date +%s)
      if [ -n "$mtime" ] && [ $((now - mtime)) -ge "$LOCK_GRACE_SECONDS" ]; then
        again=$(cat "$dir/pid" 2>/dev/null || true)
        if [ -z "$again" ]; then
          stale_name="$dir.stale.$$"
          if mv "$dir" "$stale_name" 2>/dev/null; then
            moved=$(cat "$stale_name/pid" 2>/dev/null || true)
            if [ -z "$moved" ]; then
              find "$stale_name" -depth -delete 2>/dev/null || true
              continue
            fi
            mv "$stale_name" "$dir" 2>/dev/null || true
          fi
        fi
      fi
    fi
    i=$((i + 1))
    [ "$i" -ge 600 ] && return 1
    sleep 0.2
  done
  printf '%s\n' "$$" > "$dir/pid" 2>/dev/null || true
  return 0
}

lock_release() { find "$1" -depth -delete 2>/dev/null || true; }

legacy_install_if_stale() {
  if [ ! -d "$mods" ] || [ "$lock" -nt "$mods" ]; then
    npm --prefix client ci
  fi
}

if ci_active; then
  legacy_install_if_stale
  exit $?
fi

# A fixture or a tree without the manifest keeps the old guard.
if [ ! -f "$major" ] || [ ! -f "$lock" ]; then
  legacy_install_if_stale
  exit $?
fi

deps_key() {
  {
    printf 'client-deps-v1\n'
    sha256 < "$major"
    sha256 < "$lock"
    printf 'node=%s npm=%s %s %s\n' "$(node --version 2>/dev/null)" "$(npm --version 2>/dev/null)" "$(uname -s)" "$(uname -m)"
  } | sha256 | cut -c1-16
}

root=$("$here/check_cache.sh" ensure-root 2>/dev/null || true)
key=$(deps_key)
tmpl=""
[ -n "$root" ] && tmpl="$root/nm/$key"
marker="$mods/.forge-deps-key"

# Already the install this lockfile names.
if [ -f "$marker" ] && [ "$(cat "$marker" 2>/dev/null || true)" = "$key" ]; then
  exit 0
fi

# Serialize installs of one worktree (two client recipes started together in
# one worktree would otherwise clone into the same node_modules).
install_lock=""
if [ -n "$root" ]; then
  install_lock="$root/.locks/deps-$(printf '%s' "$top" | sha256 | cut -c1-12)"
  mkdir -p "$root/.locks" 2>/dev/null || true
  lock_acquire "$install_lock" || install_lock=""
fi

# Re-check under the lock: another installer may have finished first.
if [ -f "$marker" ] && [ "$(cat "$marker" 2>/dev/null || true)" = "$key" ]; then
  [ -n "$install_lock" ] && lock_release "$install_lock"
  exit 0
fi

# A fresh or stale tree: replace from the template when one exists.
if [ -d "$mods" ]; then
  find "$mods" -depth -delete 2>/dev/null || rm -rf "$mods"
fi

if [ -n "$tmpl" ] && [ -d "$tmpl" ] && [ "$(uname -s)" = "Darwin" ]; then
  if /bin/cp -cRp "$tmpl" "$mods"; then
    if [ -f "$marker" ] && [ "$(cat "$marker" 2>/dev/null || true)" = "$key" ]; then
      [ -n "$install_lock" ] && lock_release "$install_lock"
      exit 0
    fi
    find "$mods" -depth -delete 2>/dev/null || true
  fi
fi

npm --prefix client ci
rc=$?
if [ "$rc" -ne 0 ]; then
  [ -n "$install_lock" ] && lock_release "$install_lock"
  exit "$rc"
fi

# Record the key for this install on every host; a missing or differing
# marker is what makes the deps key authoritative.
if [ -d "$mods" ]; then
  printf '%s\n' "$key" > "$marker" 2>/dev/null || true
fi

# Promote this install for the next worktree (first writer wins).
if [ -n "$tmpl" ] && [ "$(uname -s)" = "Darwin" ]; then
  mkdir -p "$(dirname "$tmpl")" 2>/dev/null || true
  promote_lock="$root/nm/.lock.$key"
  if lock_acquire "$promote_lock"; then
    if [ ! -d "$tmpl" ] || [ "$(cat "$tmpl/.forge-deps-key" 2>/dev/null || true)" != "$key" ]; then
      [ -e "$tmpl" ] && find "$tmpl" -depth -delete 2>/dev/null
      tmp="$root/nm/.tmp.$key.$$"
      find "$tmp" -depth -delete 2>/dev/null || true
      if /bin/cp -cRp "$mods" "$tmp" 2>/dev/null && [ ! -e "$tmpl" ]; then
        mv "$tmp" "$tmpl" 2>/dev/null || find "$tmp" -depth -delete 2>/dev/null
      else
        find "$tmp" -depth -delete 2>/dev/null || true
      fi
    fi
    lock_release "$promote_lock"
  fi
fi
[ -n "$install_lock" ] && lock_release "$install_lock"
exit 0
