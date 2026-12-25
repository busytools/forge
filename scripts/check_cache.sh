#!/usr/bin/env bash
# content-keyed local cache for the per-worktree checks.
#
#   check_cache.sh root                       print the cache root
#   check_cache.sh ensure-root                create the cache root and layout, refusing an unsafe root
#   check_cache.sh key [root|shell]           print the template key for this tree
#   check_cache.sh target-dir [root|shell]    print the default per-worktree target dir
#   check_cache.sh shell-env [root|shell]     print `export ...` lines for eval; promotes any
#                                             idle target with a build/ dir (partial or
#                                             failed builds included) for the calling tree's
#                                             template key when no template exists (the own
#                                             target first only when it is this workspace's
#                                             cache-root target and its recorded key is
#                                             trusted, then trusted same-workspace cached
#                                             targets, dead worktrees first), seeds, and
#                                             exports SCCACHE_BASEDIRS and the resolved
#                                             RUSTC_WRAPPER when a wrapper resolves
#   check_cache.sh seed [target] [ws] [key]   seed an absent/empty target from the template
#   check_cache.sh promote [target] [ws]      promote a cold build to the template
#   check_cache.sh fingerprint [-- path...]   content hash of the working tree (or paths)
#   check_cache.sh gc [--dry-run]             reclaim dead worktrees, old results, stale templates
#   check_cache.sh status                     print sizes, keys, templates, live worktrees
#   check_cache.sh clean-strip <target> <tree> delete path-package units from a target
#
# The root workspace and the shell crate (client/src-tauri) are two cargo
# workspaces with different dependency graphs, so each has its own target dir,
# template key and template: ws `root` (the default) uses w/<hash>/target and
# ws `shell` uses w/<hash>/shell/target. The workspace tag is part of the
# template key. shell-env exports FORGE_CHECK_CACHE_WS so a later seed or
# promote in the same recipe picks the same workspace without another argument.
#
# Nothing here runs in CI (GITHUB_ACTIONS=true or CI=true): CI keeps its own
# target dir and caches. On non-Darwin hosts the cargo template paths (seed,
# promote, shell-env) are no-ops and cargo uses its default target directory
# exactly as before; ensure-root and fingerprint run everywhere for the result
# gates.
set -u
# The default cache root lives under /private/tmp, which is world-readable:
# nothing this script creates there may be readable by another user.
umask 077

# A fingerprint temp file or an active staging directory (promote's
# .tmp.<key>.<pid> or seed's .seed.<pid>) must not survive an interrupt. The
# signal traps cover SIGINT/SIGTERM arriving mid-copy, before the script's own
# failure cleanup has run.
FP_TMP_FILE=""
STAGE_DIR=""
LOCK_DIRS=""
# Remove a directory tree, escalating past read-only modes: a failed delete
# (read-only or 0555 profile directories copied from a target) is retried
# after granting owner write and search permission. Returns 0 only when the
# path is gone: BSD find -depth -delete exits 0 on EACCES, so its status
# alone cannot prove the removal.
remove_tree() {
  local path="$1"
  [ -n "$path" ] || return 0
  find "$path" -depth -delete 2>/dev/null || true
  if [ -e "$path" ] || [ -L "$path" ]; then
    chmod -R u+rwX "$path" 2>/dev/null || true
    find "$path" -depth -delete 2>/dev/null || true
  fi
  [ ! -e "$path" ] && [ ! -L "$path" ]
}
cleanup_tmp() {
  local dir pid
  if [ -n "${FP_TMP_FILE:-}" ]; then rm -f "$FP_TMP_FILE"; FP_TMP_FILE=""; fi
  if [ -n "${LOCK_DIRS:-}" ]; then
    while IFS= read -r dir; do
      [ -n "$dir" ] || continue
      pid=$(lock_pid "$dir")
      if [ "$pid" = "$$" ]; then
        find "$dir" -depth -delete 2>/dev/null || true
      fi
    done <<EOF
$LOCK_DIRS
EOF
    LOCK_DIRS=""
  fi
  if [ -n "${STAGE_DIR:-}" ]; then
    remove_tree "$STAGE_DIR"
    STAGE_DIR=""
  fi
}
trap cleanup_tmp EXIT
trap 'cleanup_tmp; exit 130' INT
trap 'cleanup_tmp; exit 143' TERM

SCHEME="v4"

# Every cargo recipe that evals shell-env compiles with RUSTFLAGS="-D warnings", CI's
# workflow-level flag, so resolve it once here: seed, promote, status and gc
# must compute the same template key whichever environment invoked them.
RUSTFLAGS="${RUSTFLAGS:--D warnings}"
export RUSTFLAGS

in_ci() { [ "${GITHUB_ACTIONS:-}" = "true" ] || [ "${CI:-}" = "true" ]; }

sha256_stdin() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d' ' -f1
  else shasum -a 256 | cut -d' ' -f1; fi
}

repo_top() { git rev-parse --show-toplevel 2>/dev/null; }

ws_of() {
  local ws="${1:-${FORGE_CHECK_CACHE_WS:-root}}"
  case "$ws" in
    root|shell) printf '%s\n' "$ws" ;;
    *) printf 'root\n' ;;
  esac
}

cache_root() {
  local root
  if [ -n "${FORGE_CHECK_CACHE:-}" ]; then root="$FORGE_CHECK_CACHE"
  elif [ "$(uname -s)" = "Darwin" ]; then root='/private/tmp/forge-cache'
  else root="${XDG_CACHE_HOME:-$HOME/.cache}/forge-check-cache"; fi
  while [ "${#root}" -gt 1 ] && [ "${root%/}" != "$root" ]; do root="${root%/}"; done
  printf '%s\n' "$root"
}

# Why the cache root cannot be trusted, or nothing when it is safe or absent.
# A root another local user can replace or write is a build-artifact poisoning
# vector; a symlink can point anywhere.
root_problem() {
  local root="$1" uid owner
  if [ -L "$root" ]; then printf 'is a symlink\n'; return 0; fi
  if [ ! -e "$root" ]; then return 0; fi
  if [ ! -d "$root" ]; then printf 'is not a directory\n'; return 0; fi
  uid=$(id -u)
  owner=$(ls -nd "$root" 2>/dev/null | awk 'NR == 1 { print $3 }')
  if [ "$owner" != "$uid" ]; then
    printf 'is owned by uid %s, not %s\n' "${owner:-unknown}" "$uid"
    return 0
  fi
  if [ -n "$(find "$root" -maxdepth 0 \( -perm -0020 -o -perm -0002 \) -print 2>/dev/null)" ]; then
    printf 'is group or other writable\n'
  fi
  return 0
}

# Octal permission bits of a path (GNU stat, then BSD stat).
file_mode() {
  local out
  out=$(stat -c '%a' "$1" 2>/dev/null) && { printf '%s\n' "$out"; return 0; }
  out=$(stat -f '%Lp' "$1" 2>/dev/null) && { printf '%s\n' "$out"; return 0; }
  return 1
}

# Tighten a cache directory to 0700 when it grants any group or other
# permission. A directory already owner-only (a deliberately read-only 0500
# root, say) keeps its mode.
tighten_dir() {
  local path="$1" mode
  mode=$(file_mode "$path") || return 1
  case "$mode" in
    ''|*[!0-7]*) return 1 ;;
  esac
  if [ "$((8#$mode & 8#77))" -ne 0 ]; then
    chmod 700 "$path" 2>/dev/null || return 1
  fi
  return 0
}

# Create the cache root and its layout directories when absent, and refuse an
# unsafe root. Every entry point calls this before touching the cache. Existing
# directories are tightened from any group or other bits (a root created before
# umask 077 was set is 0755) so another local user cannot read the cache.
ensure_root() {
  local root reason dir
  root=$(cache_root)
  if [ ! -e "$root" ] && [ ! -L "$root" ]; then
    if ! mkdir -p "$root" 2>/dev/null; then
      printf 'check_cache: cannot create cache root %s\n' "$root" >&2
      return 1
    fi
  fi
  reason=$(root_problem "$root")
  if [ -n "$reason" ]; then
    printf 'check_cache: unsafe cache root %s: %s' "$root" "$reason" >&2
    return 1
  fi
  if ! tighten_dir "$root"; then
    printf 'check_cache: unsafe cache root %s: cannot set mode 700\n' "$root" >&2
    return 1
  fi
  for dir in w t nm results .locks; do
    if [ -L "$root/$dir" ]; then
      printf 'check_cache: unsafe cache root %s: %s is a symlink\n' "$root" "$dir" >&2
      return 1
    fi
    if [ -e "$root/$dir" ] && [ ! -d "$root/$dir" ]; then
      printf 'check_cache: unsafe cache root %s: %s is not a directory\n' "$root" "$dir" >&2
      return 1
    fi
    if [ ! -d "$root/$dir" ]; then
      if ! mkdir -p "$root/$dir" 2>/dev/null; then
        printf 'check_cache: cannot create %s\n' "$root/$dir" >&2
        return 1
      fi
    fi
    if ! tighten_dir "$root/$dir"; then
      printf 'check_cache: unsafe cache root %s: cannot set mode 700 on %s\n' "$root" "$dir" >&2
      return 1
    fi
  done
  return 0
}

# sha256 over sorted "path<TAB>blob-sha1" lines of tracked plus untracked,
# non-ignored files under the given pathspecs (the whole tree with none).
# Paths stay NUL-delimited until the file list is written, so a non-ASCII or
# quoted name is hashed raw rather than dropped as a C-quoted string.
fingerprint() {
  if [ "${1:-}" = "--" ]; then shift; fi
  local top list out
  top=$(repo_top) || return 1
  list=$(mktemp "${TMPDIR:-/tmp}/forge-fp.XXXXXX") || return 1
  FP_TMP_FILE="$list"
  out=$(
    set -o pipefail
    cd "$top" || exit 1
    python3 - "$list" "$@" <<'PY' || exit 1
import os
import subprocess
import sys

out = sys.argv[1]
pathspecs = sys.argv[2:]
raw = []
for command in (
    ["git", "ls-files", "-z", "--", *pathspecs],
    ["git", "ls-files", "-o", "--exclude-standard", "-z", "--", *pathspecs],
):
    result = subprocess.run(command, stdout=subprocess.PIPE)
    if result.returncode != 0:
        sys.exit(result.returncode)
    raw.extend(p for p in result.stdout.split(b"\0") if p)
seen = set()
kept = []
for path in sorted(raw):
    if path in seen:
        continue
    seen.add(path)
    try:
        if not os.path.exists(path) or os.path.isdir(path):
            continue
    except OSError:
        continue
    kept.append(path)
with open(os.fsencode(out), "wb") as f:
    for path in kept:
        f.write(path + b"\n")
PY
    git hash-object --stdin-paths < "$list" | python3 -c '
import os
import sys

with open(os.fsencode(sys.argv[1]), "rb") as f:
    paths = [p for p in f.read().split(b"\n") if p]
hashes = [h for h in sys.stdin.buffer.read().split(b"\n") if h]
if len(hashes) != len(paths):
    sys.exit(1)
out = sys.stdout.buffer
for path, digest in zip(paths, hashes):
    try:
        st = os.lstat(path)
    except OSError:
        sys.exit(1)
    mode = ("%o" % st.st_mode).encode()
    if os.path.islink(path):
        target = os.readlink(path)
    else:
        target = b""
    out.write(b"\0".join((path, mode, target, digest)) + b"\n")
' "$list" | sha256_stdin || exit 1
  ) || { rm -f "$list"; FP_TMP_FILE=""; return 1; }
  rm -f "$list"
  FP_TMP_FILE=""
  printf '%s\n' "$out"
  return 0
}

# The canonical RUSTC_WRAPPER identity: a symlink spelling (/run/.../sccache)
# and its real target resolve to one template key, and shell-env exports the
# resolved path so raw cargo runs the same wrapper as the recipes. A bare name
# resolves through PATH (never a file in the caller's directory), and a
# missing wrapper is treated as absent rather than stringified.
resolved_wrapper() {
  local w="${RUSTC_WRAPPER:-}"
  if [ -z "$w" ]; then return 0; fi
  case "$w" in
    */*) ;;
    *) w=$(command -v "$w" 2>/dev/null) || return 0 ;;
  esac
  [ -n "$w" ] || return 0
  [ -e "$w" ] || return 0
  python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$w" 2>/dev/null || printf '%s\n' "$w"
}

# The template key: every input a template's contents depend on. A worktree
# whose key matches the template may reuse its dependency and native
# build-script outputs; anything else builds cold and promotes its own.
# A failed tool or git stage fails the whole key rather than hashing partial
# input, so callers see no key and degrade to no cache.
template_key() {
  local top ws out wrapper
  top=$(repo_top) || return 1
  ws=$(ws_of "${1:-}")
  wrapper=$(resolved_wrapper) || return 1
  out=$(
    set -o pipefail
    (
      set -o pipefail
      cd "$top" || exit 1
      for f in rust-toolchain.toml Cargo.toml Cargo.lock clippy.toml .config/nextest.toml \
               .cargo/config.toml \
               client/src-tauri/Cargo.toml client/src-tauri/Cargo.lock; do
        if [ -f "$f" ]; then
          printf '%s\n' "$f"
          sha256_stdin < "$f" || exit 1
        else
          printf '%s absent\n' "$f"
        fi
      done
      # Tracked and untracked non-ignored manifests: a new crate not yet added
      # to git changes what the workspace builds too.
      {
        git ls-files -- 'crates/*/Cargo.toml' || exit 1
        git ls-files -o --exclude-standard -- 'crates/*/Cargo.toml' || exit 1
      } | LC_ALL=C sort -u | while IFS= read -r f; do
        [ -f "$f" ] || continue
        printf '%s\n' "$f"
        sha256_stdin < "$f" || exit 1
      done || exit 1
      vendor=$(fingerprint vendor) || exit 1
      printf 'vendor %s\n' "$vendor"
      uname_s=$(uname -s) || exit 1
      uname_m=$(uname -m) || exit 1
      uname_r=$(uname -r) || exit 1
      uname_major="${uname_r%%.*}"
      rustc_v=$(rustc -vV 2>/dev/null) || exit 1
      rustc_v=$(printf '%s' "$rustc_v" | tr '\n' ';') || exit 1
      cargo_v=$(cargo -V 2>/dev/null) || exit 1
      printf '%s|%s|%s|%s|%s|%s|%s|%s|%s|%s\n' "$SCHEME" "$ws" "$uname_s" "$uname_m" \
        "$rustc_v" "$cargo_v" "$wrapper" "$RUSTFLAGS" \
        "${CARGO_BUILD_TARGET:-}" "$uname_major"
    ) | sha256_stdin | cut -c1-16
  ) || return 1
  printf '%s\n' "$out"
  return 0
}

worktree_hash() {
  local top
  top=$(repo_top) || return 1
  printf '%s' "$top" | sha256_stdin | cut -c1-12
}

# Every existing cargo profile directory under the target, including the
# cross-compile layout `<target>/<triple>/{debug,release}`.
profile_roots() {
  local target="$1" d p
  for p in debug release; do
    [ -d "$target/$p" ] && printf '%s\n' "$target/$p"
  done
  for d in "$target"/*/; do
    [ -d "$d" ] || continue
    d="${d%/}"
    case "$(basename "$d")" in
      debug|release|doc) continue ;;
    esac
    for p in debug release; do
      [ -d "$d/$p" ] && printf '%s\n' "$d/$p"
    done
  done
  return 0
}

# Every existing rustdoc output root, including a per-triple one.
doc_roots() {
  local target="$1" d
  [ -d "$target/doc" ] && printf '%s\n' "$target/doc"
  for d in "$target"/*/; do
    [ -d "$d" ] || continue
    d="${d%/}"
    case "$(basename "$d")" in
      debug|release|doc) continue ;;
    esac
    [ -d "$d/doc" ] && printf '%s\n' "$d/doc"
  done
  return 0
}

# Which workspace a cache-root worktree target belongs to (`root` or `shell`),
# or nothing when the path is not one of this cache's worktree targets. An
# inherited CARGO_TARGET_DIR naming the OTHER workspace's cache target (a root
# shell-env reaching a shell recipe, or the reverse) is ignored so each
# workspace keeps its own target; any other caller-set value is honoured.
cache_target_ws() {
  local td rest name root
  root=$(cache_root)
  td="$1"
  while [ "${td%/}" != "$td" ]; do td="${td%/}"; done
  case "$td" in
    "$root"/w/*) ;;
    *) return 0 ;;
  esac
  rest="${td#"$root"/w/}"
  case "$rest" in
    */shell/target)
      name="${rest%/shell/target}"
      case "$name" in */*) return 0 ;; esac
      ;;
    */target)
      name="${rest%/target}"
      case "$name" in */*) return 0 ;; esac
      ;;
    *) return 0 ;;
  esac
  case "$name" in
    ''|*[!0-9a-f]*) return 0 ;;
  esac
  [ "${#name}" -eq 12 ] || return 0
  case "$rest" in
    */shell/target) printf 'shell\n' ;;
    *) printf 'root\n' ;;
  esac
}

# The default target dir: a short path under the cache root, because a long
# worktree path truncates espeak-rs-sys' phoneme file names (CLAUDE.md rule 8).
target_dir() {
  local ws top root td held
  ws=$(ws_of "${1:-}")
  root=$(cache_root)
  td="${CARGO_TARGET_DIR:-}"
  if [ -n "$td" ]; then
    while [ "${#td}" -gt 1 ] && [ "${td%/}" != "$td" ]; do td="${td%/}"; done
    held=$(cache_target_ws "$td")
    if [ -z "$held" ] || [ "$held" = "$ws" ]; then
      printf '%s\n' "$td"
      return 0
    fi
  fi
  if in_ci || [ "$(uname -s)" != "Darwin" ]; then return 0; fi
  top=$(repo_top) || return 1
  if [ "$ws" = "shell" ]; then
    printf '%s/w/%s/shell/target\n' "$root" "$(printf '%s' "$top" | sha256_stdin | cut -c1-12)"
  else
    printf '%s/w/%s/target\n' "$root" "$(printf '%s' "$top" | sha256_stdin | cut -c1-12)"
  fi
}

file_mtime() {
  local out
  out=$(stat -c '%Y' "$1" 2>/dev/null) && { printf '%s\n' "$out"; return 0; }
  out=$(stat -f '%m' "$1" 2>/dev/null) && { printf '%s\n' "$out"; return 0; }
  return 1
}

# Portable file identity `dev:ino` for a path (GNU stat, then BSD stat).
file_id() {
  local out
  out=$(stat -c '%d:%i' "$1" 2>/dev/null) && { printf '%s\n' "$out"; return 0; }
  out=$(stat -f '%d:%i' "$1" 2>/dev/null) && { printf '%s\n' "$out"; return 0; }
  return 1
}

# An atomic mkdir lock with a dead-owner reclaim. The holder writes its pid
# and, when available, its process start time (a pid can be reused; read under
# LC_ALL=C TZ=UTC so writers and waiters in different locales agree); a waiter
# that finds a dead holder, a reused pid whose start time differs, or an
# empty-pid lock older than the grace window atomically renames the stale
# directory to a private name and deletes it, verifying the owner, file
# identity and (for an empty owner) age after the rename so a fresh lock that
# raced in is restored rather than removed; reclaimers serialize on a
# per-lock mutex whose stale holder is verified against the observed owner
# before deletion and whose acquisition is re-verified as the caller's own
# before the critical section. A waiter that
# cannot get the lock within ~120 s gives up and lets the caller proceed
# unseeded - a missing template costs time, never correctness.
LOCK_GRACE_SECONDS=5
lock_write_owner() {
  local dir="$1" start
  start=$(LC_ALL=C TZ=UTC ps -o lstart= -p $$ 2>/dev/null | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
  {
    printf '%s\n' "$$"
    if [ -n "$start" ]; then printf '%s\n' "$start"; fi
  } > "$dir/pid" 2>/dev/null || true
}

lock_pid() { sed -n '1p' "$1/pid" 2>/dev/null || true; }
lock_token() { sed -n '2p' "$1/pid" 2>/dev/null || true; }

# True only when the pid file is absent (not a symlink) or a regular,
# non-symlink zero-size file; a symlinked pid entry is never classified empty,
# so an empty lock_pid read is a genuine empty owner rather than a failed read
# of a non-empty pid file.
lock_pid_file_empty() {
  local d="$1"
  [ ! -L "$d/pid" ] || return 1
  [ ! -e "$d/pid" ] || { [ -f "$d/pid" ] && [ ! -s "$d/pid" ]; }
}

lock_owner_dead() {
  local dir="$1" pid token cur
  pid=$(lock_pid "$dir")
  [ -n "$pid" ] || return 1
  kill -0 "$pid" 2>/dev/null || return 0
  token=$(lock_token "$dir")
  [ -n "$token" ] || return 1
  cur=$(LC_ALL=C TZ=UTC ps -o lstart= -p "$pid" 2>/dev/null | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
  [ -n "$cur" ] && [ "$cur" != "$token" ]
}

lock_same_owner() {
  [ "$(lock_pid "$1")" = "$2" ] && [ "$(lock_token "$1")" = "$3" ]
}

# True when a lock path is stale: a directory whose recorded owner is dead, a
# reused pid whose start token differs, or an empty-owner directory older than
# the grace window (only when its pid file is absent or empty, so a failed pid
# read never classifies a lock as empty). A live pid with no start token is
# treated as held (alive), never stale; a symlink or non-directory is never
# stale.
lock_stale_dead() {
  local dir="$1" pid mtime now
  [ -d "$dir" ] && [ ! -L "$dir" ] || return 1
  pid=$(lock_pid "$dir")
  if [ -n "$pid" ]; then
    lock_owner_dead "$dir"
    return $?
  fi
  lock_pid_file_empty "$dir" || return 1
  mtime=$(file_mtime "$dir")
  now=$(date +%s)
  [ -n "$mtime" ] && [ $((now - mtime)) -ge "$LOCK_GRACE_SECONDS" ]
}

# True when a lock path is held by a live owner (or cannot be reclaimed: a
# symlink or a non-directory entry), so a non-mutating caller must skip it.
lock_live_held() {
  local dir="$1"
  [ -L "$dir" ] && return 0
  [ -e "$dir" ] || return 1
  [ -d "$dir" ] || return 0
  ! lock_stale_dead "$dir"
}

lock_track() {
  LOCK_DIRS="${LOCK_DIRS:-}$1
"
}

lock_untrack() {
  local out="" line
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    [ "$line" = "$1" ] && continue
    out="${out}${line}
"
  done <<EOF
$LOCK_DIRS
EOF
  LOCK_DIRS="$out"
}

# Reclaim a stale per-lock reclaim mutex the caller observed: MODE is `dead`
# (owner observed as OBS_PID/OBS_TOKEN and dead) or `empty` (no owner,
# observed mtime OBS_MTIME, older than the grace window). Before moving, the
# mutex is re-read and must still match the observation: the same file
# identity, and for `dead` the same owner (still dead), or for `empty` an
# empty owner, unchanged mtime and still aged. The mutex is then moved to a
# unique tombstone and verified there against the same file identity and
# observation; it is deleted only when verified. Otherwise it is restored to
# the mutex path only when that path is still absent, and the tombstone is
# left alone otherwise. Returns 0 when reclaimed.
reclaim_stale_mutex() {
  local mutex="$1" mode="$2" obs_pid="$3" obs_token="$4" obs_mtime="$5"
  local mpid mtoken mtime mid now stale_name tomb_id tomb_mtime
  case "$mode" in
    dead|empty) ;;
    *) return 1 ;;
  esac
  [ -d "$mutex" ] && [ ! -L "$mutex" ] || return 1
  mpid=$(lock_pid "$mutex")
  mtoken=$(lock_token "$mutex")
  mtime=$(file_mtime "$mutex")
  mid=$(file_id "$mutex") || return 1
  case "$mode" in
    dead)
      [ "$mpid" = "$obs_pid" ] && [ "$mtoken" = "$obs_token" ] || return 1
      lock_owner_dead "$mutex" || return 1
      ;;
    empty)
      [ -z "$mpid" ] && [ -z "$mtoken" ] || return 1
      lock_pid_file_empty "$mutex" || return 1
      [ -n "$obs_mtime" ] && [ -n "$mtime" ] && [ "$mtime" = "$obs_mtime" ] || return 1
      now=$(date +%s)
      [ $((now - mtime)) -ge "$LOCK_GRACE_SECONDS" ] || return 1
      ;;
  esac
  stale_name="$mutex.stale.$$.$RANDOM.$RANDOM"
  while [ -e "$stale_name" ] || [ -L "$stale_name" ]; do
    stale_name="$mutex.stale.$$.$RANDOM.$RANDOM"
  done
  if ! mv "$mutex" "$stale_name" 2>/dev/null; then
    return 1
  fi
  tomb_id=$(file_id "$stale_name") || tomb_id=""
  if [ "$tomb_id" = "$mid" ]; then
    case "$mode" in
      dead)
        if lock_same_owner "$stale_name" "$obs_pid" "$obs_token" &&
           lock_owner_dead "$stale_name"; then
          find "$stale_name" -depth -delete 2>/dev/null || true
          return 0
        fi
        ;;
      empty)
        if [ -z "$(lock_pid "$stale_name")" ] &&
           lock_pid_file_empty "$stale_name" &&
           [ -z "$(lock_token "$stale_name")" ] &&
           [ "$(file_mtime "$stale_name")" = "$obs_mtime" ]; then
          now=$(date +%s)
          tomb_mtime=$(file_mtime "$stale_name")
          if [ -n "$tomb_mtime" ] &&
             [ $((now - tomb_mtime)) -ge "$LOCK_GRACE_SECONDS" ]; then
            find "$stale_name" -depth -delete 2>/dev/null || true
            return 0
          fi
        fi
        ;;
    esac
  fi
  if [ ! -e "$mutex" ] && [ ! -L "$mutex" ]; then
    mv "$stale_name" "$mutex" 2>/dev/null || true
  fi
  return 1
}

# Release the per-lock reclaim mutex only when it is still ours: the same
# file identity captured when we acquired it (MID), and either our own pid
# recorded in it or an absent/empty pid file on that same mutex (a failed
# owner write on the just-created mutex). A displaced path or another owner's
# pid is left alone.
release_owned_mutex() {
  local mutex="$1" mid="$2" cur
  [ -n "$mid" ] || return 0
  [ -d "$mutex" ] && [ ! -L "$mutex" ] || return 0
  cur=$(file_id "$mutex") || return 0
  [ "$cur" = "$mid" ] || return 0
  cur=$(lock_pid "$mutex")
  if [ "$cur" != "$$" ]; then
    [ -z "$cur" ] && lock_pid_file_empty "$mutex" || return 0
  fi
  find "$mutex" -depth -delete 2>/dev/null || true
  return 0
}

# Reclaim a lock directory whose observed owner (PID, TOKEN) was established
# dead. The lock's file identity (dev:ino) is captured before the per-lock
# mutex ($dir.reclaim) is taken and re-read under it, so a lock replaced while
# the waiter queued is not touched. The reclaimer's own mutex is re-verified
# (same file identity and its own pid) before it enters the critical section;
# a just-created mutex whose owner write failed (no pid recorded) is released
# before retrying; one whose pid file exists non-empty but could not be read is
# left for its owner. A displaced mutex path is left for its new owner and the
# wait retried. A stale mutex is verified against the owner the caller observed
# (and, for an empty owner, an unchanged mtime and age) before and after
# moving it to a unique tombstone, and deleted only when verified (see
# reclaim_stale_mutex). Under the mutex the lock owner is re-read and must
# still equal the observed (PID, TOKEN) and identity; a non-empty owner must
# still be dead, and an empty owner must still pass lock_pid_file_empty and
# remain older than the grace window. The lock is then renamed to a unique
# tombstone and verified against the same owner and identity (and, for an
# empty owner, lock_pid_file_empty and age); a racing fresh owner is restored
# in place when the lock path is still absent, otherwise the tombstone is
# left alone. Returns 0 when reclaimed.
lock_reclaim_dead() {
  local dir="$1" pid="$2" token="$3" mutex i=0 mid again_pid again_token id again_id
  local tombstone mp mt mtime now
  if [ -L "$dir" ] || [ ! -d "$dir" ]; then return 1; fi
  id=$(file_id "$dir") || return 1
  mutex="$dir.reclaim"
  while :; do
    if mkdir "$mutex" 2>/dev/null; then
      mid=$(file_id "$mutex") || mid=""
      lock_write_owner "$mutex"
      again_id=$(file_id "$mutex") || again_id=""
      again_pid=$(lock_pid "$mutex")
      if [ -n "$mid" ] && [ "$again_id" = "$mid" ] && [ "$again_pid" = "$$" ]; then
        break
      fi
      # Same inode and no pid recorded (the owner write failed):
      # release_owned_mutex deletes only when lock_pid_file_empty holds (an
      # absent or empty pid file); a non-empty unreadable pid file is left for
      # its owner.
      if [ -n "$mid" ] && [ "$again_id" = "$mid" ] && [ -z "$again_pid" ]; then
        release_owned_mutex "$mutex" "$mid"
      fi
    else
      if [ -L "$mutex" ]; then return 1; fi
      if [ -e "$mutex" ] && [ ! -d "$mutex" ]; then return 1; fi
      if [ -d "$mutex" ]; then
        if lock_owner_dead "$mutex"; then
          mp=$(lock_pid "$mutex")
          mt=$(lock_token "$mutex")
          if reclaim_stale_mutex "$mutex" dead "$mp" "$mt" ""; then continue; fi
        else
          mp=$(lock_pid "$mutex")
          if [ -z "$mp" ] && lock_pid_file_empty "$mutex"; then
            mtime=$(file_mtime "$mutex")
            now=$(date +%s)
            if [ -n "$mtime" ] && [ $((now - mtime)) -ge "$LOCK_GRACE_SECONDS" ]; then
              if reclaim_stale_mutex "$mutex" empty "" "" "$mtime"; then continue; fi
            fi
          fi
        fi
      fi
    fi
    i=$((i + 1))
    [ "$i" -ge 200 ] && return 1
    sleep 0.05
  done
  again_pid=$(lock_pid "$dir")
  again_token=$(lock_token "$dir")
  again_id=$(file_id "$dir") || again_id=""
  if [ "$again_pid" != "$pid" ] || [ "$again_token" != "$token" ] || [ "$again_id" != "$id" ]; then
    release_owned_mutex "$mutex" "$mid"
    return 1
  fi
  if [ -n "$pid" ] || [ -n "$token" ]; then
    if ! lock_owner_dead "$dir"; then
      release_owned_mutex "$mutex" "$mid"
      return 1
    fi
  else
    if ! lock_pid_file_empty "$dir"; then
      release_owned_mutex "$mutex" "$mid"
      return 1
    fi
    now=$(date +%s)
    mtime=$(file_mtime "$dir")
    if [ -z "$mtime" ] || [ $((now - mtime)) -lt "$LOCK_GRACE_SECONDS" ]; then
      release_owned_mutex "$mutex" "$mid"
      return 1
    fi
  fi
  tombstone="$dir.stale.$$.$RANDOM.$RANDOM"
  while [ -e "$tombstone" ] || [ -L "$tombstone" ]; do
    tombstone="$dir.stale.$$.$RANDOM.$RANDOM"
  done
  if ! mv "$dir" "$tombstone" 2>/dev/null; then
    release_owned_mutex "$mutex" "$mid"
    return 1
  fi
  again_id=$(file_id "$tombstone") || again_id=""
  if [ "$again_id" = "$id" ] && lock_same_owner "$tombstone" "$pid" "$token"; then
    if [ -n "$pid" ] || [ -n "$token" ]; then
      find "$tombstone" -depth -delete 2>/dev/null || true
      release_owned_mutex "$mutex" "$mid"
      return 0
    fi
    if lock_pid_file_empty "$tombstone"; then
      now=$(date +%s)
      mtime=$(file_mtime "$tombstone")
      if [ -n "$mtime" ] && [ $((now - mtime)) -ge "$LOCK_GRACE_SECONDS" ]; then
        find "$tombstone" -depth -delete 2>/dev/null || true
        release_owned_mutex "$mutex" "$mid"
        return 0
      fi
    fi
  fi
  if [ ! -e "$dir" ] && [ ! -L "$dir" ]; then
    mv "$tombstone" "$dir" 2>/dev/null || true
  fi
  release_owned_mutex "$mutex" "$mid"
  return 1
}

# Non-blocking acquisition: mkdir, and if the directory already exists with a
# dead owner (or an aged empty owner) reclaim it once and retry.
lock_try_acquire() {
  local dir="$1" pid token mtime now
  if ! mkdir "$dir" 2>/dev/null; then
    [ -d "$dir" ] && [ ! -L "$dir" ] || return 1
    pid=$(lock_pid "$dir")
    token=$(lock_token "$dir")
    if [ -n "$pid" ]; then
      lock_owner_dead "$dir" || return 1
      lock_reclaim_dead "$dir" "$pid" "$token" || return 1
    else
      lock_pid_file_empty "$dir" || return 1
      mtime=$(file_mtime "$dir")
      now=$(date +%s)
      [ -n "$mtime" ] && [ $((now - mtime)) -ge "$LOCK_GRACE_SECONDS" ] || return 1
      lock_reclaim_dead "$dir" "" "" || return 1
    fi
    mkdir "$dir" 2>/dev/null || return 1
  fi
  lock_write_owner "$dir"
  lock_track "$dir"
  return 0
}

lock_acquire() {
  local dir="$1" max_seconds="${2:-120}" i=0 limit pid token mtime now
  case "$max_seconds" in ''|*[!0-9]*) max_seconds=120 ;; esac
  limit=$((max_seconds * 5))
  while ! mkdir "$dir" 2>/dev/null; do
    if [ ! -d "$dir" ] || [ -L "$dir" ]; then return 1; fi
    pid=$(lock_pid "$dir")
    token=$(lock_token "$dir")
    if [ -n "$pid" ]; then
      if lock_owner_dead "$dir"; then
        if lock_reclaim_dead "$dir" "$pid" "$token"; then continue; fi
      fi
    else
      if lock_pid_file_empty "$dir"; then
        mtime=$(file_mtime "$dir")
        now=$(date +%s)
        if [ -n "$mtime" ] && [ $((now - mtime)) -ge "$LOCK_GRACE_SECONDS" ]; then
          if lock_reclaim_dead "$dir" "" ""; then continue; fi
        fi
      fi
    fi
    i=$((i + 1))
    [ "$i" -ge "$limit" ] && return 1
    sleep 0.2
  done
  lock_write_owner "$dir"
  lock_track "$dir"
  return 0
}

lock_release() {
  lock_untrack "$1"
  find "$1" -depth -delete 2>/dev/null || true
}

# Absolute spelling of a path, preserving a symlinked spelling as cargo saw
# it in CARGO_TARGET_DIR (cargo embeds the literal value it was given).
abs_target() {
  case "$1" in
    /*) printf '%s\n' "$1" ;;
    *) printf '%s/%s\n' "$(pwd)" "$1" ;;
  esac
}

# Record the promoter's target path in the template and the files carrying it:
# the text files that reference the path and the binary files with their
# owning crate (build-script outputs, dep-info files and generated build trees
# carry absolute paths). A seed later rewrites the text references to its own
# target, byte-replaces equal-length binary references in place, and drops the
# artifacts of crates listed in .forge-template-rerun when the path lengths
# differ. The metadata files stay in the template and are removed from a
# seeded target.
record_template_paths() {
  local tmp="$1" src="$2"
  python3 - "$tmp" "$src" <<'PY'
import os
import re
import sys

root = sys.argv[1]
old = sys.argv[2].encode()
refs = []
binrefs = []
rerun = set()
hash_re = re.compile(r"^(.*)-[0-9a-f]{16}$")


def owner_of(rel):
    parts = rel.split("/")
    for i, part in enumerate(parts):
        if part in ("build", ".fingerprint") and i + 1 < len(parts):
            m = hash_re.match(parts[i + 1])
            return m.group(1) if m else parts[i + 1]
    return None


for dirpath, _dirnames, filenames in os.walk(root):
    for name in filenames:
        path = os.path.join(dirpath, name)
        if os.path.islink(path):
            continue
        try:
            with open(path, "rb") as f:
                data = f.read()
        except OSError:
            continue
        if old not in data:
            continue
        rel = os.path.relpath(path, root)
        text = b"\0" not in data
        if text:
            try:
                data.decode("utf-8")
            except UnicodeDecodeError:
                text = False
        if text:
            refs.append(rel)
        else:
            owner = owner_of(rel)
            if owner is None:
                sys.stderr.write(
                    "check_cache: binary reference to the target path in %s has no owning crate\n"
                    % rel
                )
                sys.exit(2)
            rerun.add(owner)
            binrefs.append((owner, rel))

with open(os.path.join(root, ".forge-template-src"), "wb") as f:
    f.write(old + b"\n")
with open(os.path.join(root, ".forge-template-refs"), "wb") as f:
    for rel in sorted(refs):
        f.write(rel.encode() + b"\n")
with open(os.path.join(root, ".forge-template-binrefs"), "wb") as f:
    for crate, rel in sorted(binrefs):
        f.write(crate.encode() + b"\t" + rel.encode() + b"\n")
with open(os.path.join(root, ".forge-template-rerun"), "wb") as f:
    for crate in sorted(rerun):
        f.write(crate.encode() + b"\n")
PY
}

# Rewrite the template's recorded path references in a freshly seeded target
# to the seeded target's own path, verify none of the old path remains in the
# listed files, and remove the template metadata from the seeded target. Text
# references are always rewritten; binary references can only be byte-replaced
# when the old and new paths have the same length, so a length mismatch leaves
# them to the rerun fallback in seed. A patched Mach-O executable or library
# has its code signature invalidated, so it is re-signed ad hoc and verified;
# when that is not possible the owning crate is recorded for the rerun
# fallback in .forge-seed-rerun.
relocate_seeded() {
  local target="$1" tmpl="$2" new_src="${3:-}"
  if [ -z "$new_src" ]; then new_src=$(abs_target "$target"); fi
  python3 - "$target" "$tmpl" "$new_src" <<'PY'
import os
import stat
import struct
import subprocess
import sys

target = sys.argv[1]
tmpl = sys.argv[2]
new = sys.argv[3].encode()
meta = (
    ".forge-template-src",
    ".forge-template-refs",
    ".forge-template-binrefs",
    ".forge-template-rerun",
)
MACHO_THIN = {
    b"\xcf\xfa\xed\xfe": "<",
    b"\xce\xfa\xed\xfe": "<",
    b"\xfe\xed\xfa\xcf": ">",
    b"\xfe\xed\xfa\xce": ">",
}
MACHO_FAT = {
    b"\xca\xfe\xba\xbe",
    b"\xbe\xba\xfe\xca",
    b"\xca\xfe\xba\xbf",
    b"\xbf\xba\xfe\xca",
}
MH_OBJECT = 1


def read_lines(path):
    if os.path.islink(path) or not os.path.isfile(path):
        return []
    with open(path, "rb") as f:
        return [line for line in f.read().split(b"\n") if line]


def rewrite(rel, old):
    if rel.startswith(b"/") or b".." in rel.split(b"/"):
        sys.stderr.write(
            "check_cache: refusing unsafe template reference %r\n" % rel
        )
        sys.exit(2)
    path = os.path.join(target.encode(), rel)
    if os.path.islink(path) or not os.path.isfile(path):
        sys.stderr.write(
            "check_cache: template reference missing or symlinked: %r\n" % rel
        )
        sys.exit(2)
    st = os.stat(path)
    mode = stat.S_IMODE(st.st_mode)
    with open(path, "rb") as f:
        data = f.read()
    updated = data.replace(old, new)
    changed = updated != data
    if changed:
        # CMake writes some build-tree files read-only; grant owner write for
        # the rewrite and restore the original mode and times afterwards.
        if not mode & stat.S_IWUSR:
            os.chmod(path, mode | stat.S_IWUSR)
        try:
            with open(path, "wb") as f:
                f.write(updated)
        finally:
            os.chmod(path, mode)
            os.utime(path, ns=(st.st_atime_ns, st.st_mtime_ns))
    with open(path, "rb") as f:
        if old in f.read():
            sys.stderr.write(
                "check_cache: stale template path remains in %r\n" % rel
            )
            sys.exit(2)
    return changed, st


def needs_signing(path):
    with open(path, "rb") as f:
        head = f.read(16)
    if len(head) < 4:
        return False
    magic = head[:4]
    if magic in MACHO_FAT:
        return True
    endian = MACHO_THIN.get(magic)
    if endian is None:
        return False
    if len(head) < 16:
        return True
    filetype = struct.unpack(endian + "I", head[12:16])[0]
    # Object files are not signature-checked at link; every other Mach-O file
    # type (executables, dylibs, bundles) must carry a valid signature.
    return filetype != MH_OBJECT


def resign(path, st):
    mode = stat.S_IMODE(st.st_mode)
    try:
        if not mode & stat.S_IWUSR:
            os.chmod(path, mode | stat.S_IWUSR)
        signed = subprocess.run(
            ["codesign", "-f", "-s", "-", os.fsdecode(path)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        if signed.returncode != 0:
            return False
        verified = subprocess.run(
            ["codesign", "-v", os.fsdecode(path)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        return verified.returncode == 0
    except OSError:
        return False
    finally:
        try:
            os.chmod(path, mode)
            os.utime(path, ns=(st.st_atime_ns, st.st_mtime_ns))
        except OSError:
            pass


def relocate():
    src_file = os.path.join(tmpl, ".forge-template-src")
    if os.path.islink(src_file) or not os.path.isfile(src_file):
        sys.stderr.write(
            "check_cache: template %s has no .forge-template-src metadata\n" % tmpl
        )
        sys.exit(2)
    with open(src_file, "rb") as f:
        old = f.read().rstrip(b"\n")
    if not old:
        sys.stderr.write(
            "check_cache: template %s has empty .forge-template-src metadata\n" % tmpl
        )
        sys.exit(2)

    rerun = set()
    if old != new:
        for rel in read_lines(os.path.join(tmpl, ".forge-template-refs")):
            rewrite(rel, old)
        binrefs = os.path.join(tmpl, ".forge-template-binrefs")
        if (
            len(old) == len(new)
            and not os.path.islink(binrefs)
            and os.path.isfile(binrefs)
        ):
            for line in read_lines(binrefs):
                crate, sep, rel = line.partition(b"\t")
                if not sep or not crate or not rel:
                    sys.stderr.write(
                        "check_cache: malformed template binary reference %r\n" % line
                    )
                    sys.exit(2)
                changed, st = rewrite(rel, old)
                if not changed:
                    continue
                path = os.path.join(target.encode(), rel)
                if not needs_signing(path):
                    continue
                if resign(path, st):
                    continue
                rerun.add(crate)
                try:
                    os.unlink(path)
                except OSError:
                    pass

    for name in meta:
        path = os.path.join(target, name)
        if os.path.lexists(path):
            os.unlink(path)
    seed_rerun = os.path.join(target, ".forge-seed-rerun")
    if os.path.lexists(seed_rerun):
        os.unlink(seed_rerun)
    if rerun:
        with open(seed_rerun, "wb") as f:
            for crate in sorted(rerun):
                f.write(crate + b"\n")


try:
    relocate()
except Exception as exc:
    detail = str(exc).replace("\n", " ") or exc.__class__.__name__
    sys.stderr.write("check_cache: template relocation failed: %s\n" % detail)
    sys.exit(2)
PY
}

# Print the path-package and target names of the root and shell workspaces,
# one per line, or fail when cargo cannot read either existing manifest's
# metadata (--locked, so a stale lock file is a failure rather than a wait).
workspace_names() {
  local top="$1"
  (
    set -o pipefail
    {
      ( cd "$top" && cargo metadata --format-version 1 --locked 2>/dev/null ) || exit 1
      if [ -f "$top/client/src-tauri/Cargo.toml" ]; then
        ( cd "$top" && cargo metadata --format-version 1 --locked \
            --manifest-path client/src-tauri/Cargo.toml 2>/dev/null ) || exit 1
      fi
    } | python3 -c '
import json, sys
dec = json.JSONDecoder()
s = sys.stdin.read()
i = 0
names = set()
while i < len(s):
    while i < len(s) and s[i].isspace():
        i += 1
    if i >= len(s):
        break
    m, j = dec.raw_decode(s, i)
    i = j
    for p in m.get("packages", []):
        if p.get("source") is None:
            names.add(p["name"])
            for t in p.get("targets", []):
                names.add(t["name"])
if not names:
    sys.exit(1)
print("\n".join(sorted(names)))
'
  ) || return 1
}

# Remove a crate's build-script output and fingerprint-from-run entries under
# every profile root, both the old `build/<pkg>-<hash>` and the new
# `build/<pkg>/<hash>` cargo layouts, so its build script reruns.
drop_crate_artifacts() {
  local target="$1" crate="$2" raw us prof d base suf f
  raw="$crate"
  us=$(printf '%s' "$crate" | tr '-' '_')
  while IFS= read -r prof; do
    [ -n "$prof" ] || continue
    for d in "$prof/build/$raw" "$prof/build/$us"; do
      [ -e "$d" ] && find "$d" -depth -delete 2>/dev/null
    done
    for d in "$prof/build/$raw"-* "$prof/build/$us"-*; do
      [ -d "$d" ] || continue
      base=$(basename "$d")
      suf="${base##*-}"
      [ "${#suf}" -eq 16 ] || continue
      case "$suf" in *[!0-9a-f]*) continue ;; esac
      find "$d" -depth -delete 2>/dev/null
    done
    for f in "$prof/.fingerprint/$raw"-*/run "$prof/.fingerprint/$us"-*/run; do
      [ -f "$f" ] && rm -f "$f"
    done
  done <<< "$(profile_roots "$target")"
}

# Write a file atomically with a mode-0600 temp file in the destination
# directory, so a symlink planted at the destination is replaced rather than
# followed and a killed writer leaves no half-written file.
write_atomic() {
  local dest="$1" tmp
  tmp=$(mktemp "$(dirname "$dest")/.$(basename "$dest").XXXXXX" 2>/dev/null) || return 1
  if ! cat > "$tmp" 2>/dev/null; then rm -f "$tmp"; return 1; fi
  if mv -f "$tmp" "$dest" 2>/dev/null; then return 0; fi
  rm -f "$tmp"
  return 1
}

# True when the target holds anything besides the cache's own marker.
target_has_files() {
  local target="$1"
  [ -d "$target" ] || return 1
  [ -n "$(find "$target" -mindepth 1 -maxdepth 1 ! -name '.forge-seed-key' -print 2>/dev/null | head -1)" ]
}

# True when a recorded keyed_at is a positive epoch: decimal digits with at
# most one dot and at least one nonzero digit.
keyed_at_valid() {
  local v="$1"
  [ -n "$v" ] || return 1
  case "$v" in *[!0-9.]*) return 1 ;; esac
  case "$v" in *.*.*) return 1 ;; esac
  case "$v" in *[1-9]*) return 0 ;; esac
  return 1
}

# Record a cache-root worktree target for gc and promotion. Only targets
# matching $root/w/*/target and $root/w/*/*/target are recorded: a caller-set
# CARGO_TARGET_DIR elsewhere is not gc's. Written even when no template exists
# yet, because the first cold target is the largest one a dead worktree can
# leave behind. keyed_at is the epoch this target first recorded the key, kept
# across rewrites of the same key when valid and stamped afresh when the key
# changes; an empty key drops the recorded key and epoch so a build under
# changed inputs cannot inherit the old stamp. A regular .forge-seed-key
# marker is trusted ahead of the meta stamp (marker-first trust), so an
# old-key marker surviving a key change and revert would round-trip the old
# key into trust; the marker is cleared when its first field differs from the
# written key or when the key is dropped.
write_meta() {
  local target="$1" ws="${2:-root}" key="${3:-}" top root parent tmp
  local old_key="" old_keyed_at="" new_key="" new_keyed_at="" now
  root=$(cache_root)
  case "$target" in
    "$root"/w/*/target|"$root"/w/*/*/target) ;;
    *) return 0 ;;
  esac
  top=$(repo_top) || return 0
  parent=$(dirname "$target")
  mkdir -p "$parent" 2>/dev/null || return 0
  if [ -f "$parent/meta" ] && [ ! -L "$parent/meta" ]; then
    old_key=$(sed -n 's/^key=//p' "$parent/meta" 2>/dev/null | head -1)
    old_keyed_at=$(sed -n 's/^keyed_at=//p' "$parent/meta" 2>/dev/null | head -1)
  fi
  now=$(date +%s)
  if [ -n "$key" ]; then
    new_key="$key"
    if [ "$key" = "$old_key" ] && keyed_at_valid "$old_keyed_at"; then
      new_keyed_at="$old_keyed_at"
    else
      new_keyed_at=$(python3 -c 'import time; print("%.6f" % time.time())' 2>/dev/null) || new_keyed_at="$now"
    fi
  fi
  if [ ! -L "$target/.forge-seed-key" ] && [ -f "$target/.forge-seed-key" ]; then
    if [ -z "$key" ] ||
       [ "$(cut -d'|' -f1 "$target/.forge-seed-key" 2>/dev/null)" != "$key" ]; then
      rm -f "$target/.forge-seed-key" 2>/dev/null || true
    fi
  fi
  tmp=$(mktemp "$parent/.meta.XXXXXX" 2>/dev/null) || return 0
  {
    printf 'worktree=%s\n' "$top"
    printf 'workspace=%s\n' "$ws"
    printf 'target=%s\n' "$target"
    printf 'created=%s\n' "$now"
    if [ -n "$new_key" ]; then printf 'key=%s\n' "$new_key"; fi
    if [ -n "$new_keyed_at" ]; then printf 'keyed_at=%s\n' "$new_keyed_at"; fi
    if [ ! -L "$target/.forge-seed-key" ] && [ -f "$target/.forge-seed-key" ]; then
      printf 'template=%s\n' "$(cut -d'|' -f2 "$target/.forge-seed-key")"
    fi
  } > "$tmp" 2>/dev/null || { rm -f "$tmp"; return 0; }
  mv -f "$tmp" "$parent/meta" 2>/dev/null || rm -f "$tmp"
  return 0
}

# True when the target's build key can be trusted as k: a regular
# .forge-seed-key names k, or the parent meta records key k with a valid
# keyed_at epoch and some build output under a profile root was modified at
# or after that epoch. Build output means the profile root itself or its
# build, deps, .fingerprint and incremental subdirectories (by directory
# mtime), any file under the profile root's .fingerprint tree, or any file
# under a build/<pkg>/<digest>/fingerprint tree.
target_trusted_for() {
  local target="$1" k="$2"
  [ -n "$k" ] || return 1
  python3 - "$target" "$k" <<'PY'
import math
import os
import stat
import sys

target, key = sys.argv[1], sys.argv[2]
if os.path.islink(target) or not os.path.isdir(target):
    sys.exit(1)


def profile_roots(root):
    roots = []
    for name in ("debug", "release"):
        path = os.path.join(root, name)
        if os.path.isdir(path) and not os.path.islink(path):
            roots.append(path)
    try:
        names = sorted(os.listdir(root))
    except OSError:
        return roots
    for name in names:
        if name in ("debug", "release", "doc"):
            continue
        path = os.path.join(root, name)
        if not os.path.isdir(path) or os.path.islink(path):
            continue
        for profile in ("debug", "release"):
            prof = os.path.join(path, profile)
            if os.path.isdir(prof) and not os.path.islink(prof):
                roots.append(prof)
    return roots


def fingerprint_newer(fp, keyed_at):
    for dirpath, _dirnames, filenames in os.walk(fp):
        for name in filenames:
            try:
                st = os.lstat(os.path.join(dirpath, name))
            except OSError:
                continue
            if st.st_mtime >= keyed_at:
                return True
    return False


def build_output_newer(root_target, keyed_at):
    for prof in profile_roots(root_target):
        paths = [prof] + [
            os.path.join(prof, name)
            for name in ("build", "deps", ".fingerprint", "incremental")
        ]
        for path in paths:
            try:
                st = os.lstat(path)
            except OSError:
                continue
            if stat.S_ISDIR(st.st_mode) and st.st_mtime >= keyed_at:
                return True
        fp = os.path.join(prof, ".fingerprint")
        if os.path.isdir(fp) and not os.path.islink(fp):
            if fingerprint_newer(fp, keyed_at):
                return True
        build_dir = os.path.join(prof, "build")
        try:
            packages = sorted(os.listdir(build_dir))
        except OSError:
            packages = []
        for pkg in packages:
            pkg_dir = os.path.join(build_dir, pkg)
            if not os.path.isdir(pkg_dir) or os.path.islink(pkg_dir):
                continue
            try:
                hashes = sorted(os.listdir(pkg_dir))
            except OSError:
                continue
            for digest in hashes:
                fp = os.path.join(pkg_dir, digest, "fingerprint")
                if os.path.isdir(fp) and not os.path.islink(fp):
                    if fingerprint_newer(fp, keyed_at):
                        return True
    return False


marker = os.path.join(target, ".forge-seed-key")
if not os.path.islink(marker) and os.path.isfile(marker):
    try:
        with open(marker, "rb") as f:
            first = f.read().split(b"|", 1)[0].decode("utf-8", "replace")
    except OSError:
        first = ""
    if first == key:
        sys.exit(0)

meta_path = os.path.join(os.path.dirname(target), "meta")
if os.path.islink(meta_path) or not os.path.isfile(meta_path):
    sys.exit(1)
values = {}
try:
    with open(meta_path, encoding="utf-8") as f:
        for line in f:
            name, sep, value = line.rstrip("\n").partition("=")
            if not sep:
                continue
            if name in values:
                sys.exit(1)
            values[name] = value
except (OSError, UnicodeDecodeError):
    sys.exit(1)
if values.get("key") != key:
    sys.exit(1)
try:
    keyed_at = float(values.get("keyed_at", ""))
except ValueError:
    sys.exit(1)
if not math.isfinite(keyed_at) or keyed_at <= 0:
    sys.exit(1)
sys.exit(0 if build_output_newer(target, keyed_at) else 1)
PY
}

# Remove everything a seeded worktree must rebuild from its own tree: every
# path package's build-script output, dep artifacts (rlib, rmeta, dep-info,
# test binaries), fingerprint entries, incremental state, uplifted profile
# binaries and libraries, and rustdoc output. A name matches only as itself or
# followed by a cargo hash (16 hex) or an incremental hash (base36), so a
# registry crate whose name merely starts with a path target's name stays.
# Deleting the fingerprint and dep artifacts as well as the build output is
# what makes a stale reuse impossible: cargo finds no unit to keep, so a
# source edit is compiled from the worktree's tree whatever its mtime.
# Registry crates and their build-script output stay.
strip_with_names() {
  local names="$1" target="$2" roots docs
  roots=$(profile_roots "$target")
  docs=$(doc_roots "$target")
  python3 - "$roots" "$docs" "$names" <<'PY'
import errno
import os
import re
import sys

roots = [p for p in sys.argv[1].split("\n") if p]
docs = [p for p in sys.argv[2].split("\n") if p]
names = [n for n in sys.argv[3].split("\n") if n]
errors = []


def record(exc):
    if isinstance(exc, FileNotFoundError) or getattr(exc, "errno", None) == errno.ENOENT:
        return
    errors.append(exc)


def remove(path):
    if os.path.islink(path) or os.path.isfile(path):
        try:
            os.unlink(path)
        except OSError as exc:
            record(exc)
        return
    if not os.path.isdir(path):
        return
    for dirpath, dirnames, filenames in os.walk(path, topdown=False, onerror=record):
        for name in filenames:
            try:
                os.unlink(os.path.join(dirpath, name))
            except OSError as exc:
                record(exc)
        for name in dirnames:
            full = os.path.join(dirpath, name)
            try:
                if os.path.islink(full):
                    os.unlink(full)
                else:
                    os.rmdir(full)
            except OSError as exc:
                record(exc)
    try:
        os.rmdir(path)
    except OSError as exc:
        record(exc)


variants = set()
for name in names:
    variants.add(name)
    variants.add(name.replace("-", "_"))
alt = "|".join(re.escape(v) for v in sorted(variants, key=len, reverse=True))
deps_re = re.compile(r"^(?:lib)?(?:%s)-[0-9a-f]{16}(?:\..*)?$" % alt)
hash_re = re.compile(r"^(?:%s)-[0-9a-f]{16}$" % alt)
incremental_re = re.compile(r"^(?:%s)-[0-9a-z]+$" % alt)
fixed_bins = [
    "forge",
    "forge-browser",
    "forge-protocol-client",
    "forge-fold-cost",
    "forge-client",
]
lib_exts = ["rlib", "rmeta", "d", "a", "dylib", "so"]


def scan(dirpath, regex):
    try:
        entries = list(os.scandir(dirpath))
    except OSError as exc:
        record(exc)
        return
    for entry in entries:
        if regex.match(entry.name):
            remove(entry.path)


for root in roots:
    for name in variants:
        for path in (
            os.path.join(root, name),
            os.path.join(root, name + ".d"),
            os.path.join(root, "examples", name),
            os.path.join(root, "examples", name + ".d"),
            os.path.join(root, "build", name),
        ):
            remove(path)
        for ext in lib_exts:
            remove(os.path.join(root, "lib" + name + "." + ext))
    for bin_name in fixed_bins:
        remove(os.path.join(root, bin_name))
        remove(os.path.join(root, bin_name + ".d"))
    for ext in lib_exts:
        remove(os.path.join(root, "libforge_client." + ext))
    remove(os.path.join(root, "transcribe-libs"))
    scan(os.path.join(root, "deps"), deps_re)
    scan(os.path.join(root, ".fingerprint"), hash_re)
    scan(os.path.join(root, "incremental"), incremental_re)
    scan(os.path.join(root, "build"), hash_re)
    scan(os.path.join(root, "examples"), deps_re)

for doc in docs:
    for name in variants:
        remove(os.path.join(doc, name))
        remove(os.path.join(doc, "src", name))

if errors:
    sys.exit(1)
PY
}

# The CLI entry point: read the workspace names for top and strip them from
# target.
clean_strip() {
  local target="$1" top="$2" names
  names=$(workspace_names "$top") || return 1
  strip_with_names "$names" "$target"
}

# A template is usable only when it is a real directory carrying the relocation
# metadata that pre-relocation templates lacked. A template without that
# metadata would seed embedded absolute paths pointing at a foreign or dead
# target, so it is treated as absent.
template_usable() {
  local tmpl="$1"
  [ ! -L "$tmpl" ] && [ -d "$tmpl" ] &&
    [ ! -L "$tmpl/.forge-template-src" ] && [ -f "$tmpl/.forge-template-src" ] &&
    [ -s "$tmpl/.forge-template-src" ]
}

seed() {
  local target="${1:-}" ws k top root tmpl marker lock tlock parent stage
  local old_src new_src old_len new_len drop_rerun seed_start remaining
  if in_ci || [ "$(uname -s)" != "Darwin" ]; then return 0; fi
  ws=$(ws_of "${2:-}")
  top=$(repo_top) || return 0
  target="${target:-$(target_dir "$ws")}"
  [ -n "$target" ] || return 0
  root=$(cache_root)
  ensure_root >/dev/null || return 0
  k="${3:-}"
  if [ "${#k}" -ne 16 ]; then
    k=$(template_key "$ws") || k=""
  fi
  if [ -n "$k" ]; then
    case "$k" in
      *[!0-9a-f]*) k=$(template_key "$ws") || k="" ;;
    esac
  fi
  if [ -z "$k" ] || [ "${#k}" -ne 16 ]; then
    write_meta "$target" "$ws" ""
    printf '[cache] seed skipped for %s: cannot compute template key\n' "$target" >&2
    return 0
  fi
  write_meta "$target" "$ws" "$k"
  marker="$target/.forge-seed-key"
  if [ ! -L "$marker" ] && [ -f "$marker" ] && [ "$(cut -d'|' -f1 "$marker")" = "$k" ]; then return 0; fi
  # Never overwrite a real warm target that was built without a seed.
  if target_has_files "$target"; then return 0; fi
  tmpl="$root/t/$k"
  if ! template_usable "$tmpl"; then return 0; fi
  parent=$(dirname "$target")
  if ! mkdir -p "$parent"; then
    printf '[cache] seed failed for %s (key %s): cannot create target parent\n' "$target" "$k" >&2
    return 0
  fi
  # Serialize seeds of one target: `just check` runs four groups that each
  # eval shell-env, and cargo must not start on a half-cloned directory.
  lock="$parent/.lock"
  seed_start=$(date +%s)
  if ! lock_acquire "$lock" 120; then
    printf '[cache] seed skipped for %s (key %s): directory lock busy\n' "$target" "$k" >&2
    return 0
  fi
  # Hold the template's key lock across the copy so gc skips it while a seed
  # is reading it, and re-check the template once the lock is held. Both
  # waits share one 120 s budget so a held directory lock cannot add a second
  # full wait.
  tlock="$root/t/.lock.$k"
  remaining=$((120 - ($(date +%s) - seed_start)))
  if [ "$remaining" -le 0 ]; then
    printf '[cache] seed skipped for %s (key %s): template lock busy\n' "$target" "$k" >&2
    lock_release "$lock"
    return 0
  fi
  if ! lock_acquire "$tlock" "$remaining"; then
    printf '[cache] seed skipped for %s (key %s): template lock busy\n' "$target" "$k" >&2
    lock_release "$lock"
    return 0
  fi
  if ! template_usable "$tmpl"; then
    printf '[cache] seed skipped for %s (key %s): template disappeared\n' "$target" "$k" >&2
    lock_release "$tlock"; lock_release "$lock"; return 0
  fi
  if [ ! -L "$marker" ] && [ -f "$marker" ] && [ "$(cut -d'|' -f1 "$marker")" = "$k" ]; then
    lock_release "$tlock"; lock_release "$lock"; return 0
  fi
  if target_has_files "$target"; then
    lock_release "$tlock"; lock_release "$lock"; return 0
  fi
  # Clone into a sibling staging directory, prepare the clone there, then
  # rename into place: a failed copy or interrupt never leaves a partial
  # markerless target, and the target appears complete with its marker.
  stage="$parent/.seed.$$"
  remove_tree "$stage"
  STAGE_DIR="$stage"
  if ! /bin/cp -cRp "$tmpl" "$stage"; then
    remove_tree "$stage"
    STAGE_DIR=""
    printf '[cache] seed failed for %s (key %s): copy failed\n' "$target" "$k" >&2
    lock_release "$tlock"; lock_release "$lock"
    return 0
  fi
  new_src=$(abs_target "$target")
  old_src=$(cat "$tmpl/.forge-template-src" 2>/dev/null || true)
  drop_rerun=0
  if [ -n "$old_src" ] && [ "$old_src" != "$new_src" ]; then
    old_len=$(printf '%s' "$old_src" | wc -c | tr -d ' ')
    new_len=$(printf '%s' "$new_src" | wc -c | tr -d ' ')
    if [ "$old_len" -ne "$new_len" ] ||
       [ -L "$tmpl/.forge-template-binrefs" ] ||
       [ ! -f "$tmpl/.forge-template-binrefs" ]; then
      drop_rerun=1
    fi
  fi
  if ! relocate_seeded "$stage" "$tmpl" "$new_src"; then
    remove_tree "$stage"
    STAGE_DIR=""
    printf '[cache] seed failed for %s (key %s): relocation failed\n' "$target" "$k" >&2
    lock_release "$tlock"; lock_release "$lock"
    return 0
  fi
  if [ "$drop_rerun" -eq 1 ] && [ -f "$tmpl/.forge-template-rerun" ]; then
    while IFS= read -r crate; do
      [ -n "$crate" ] || continue
      drop_crate_artifacts "$stage" "$crate"
    done < "$tmpl/.forge-template-rerun"
  fi
  # relocate_seeded names crates whose Mach-O binaries could not be re-signed
  # after byte relocation; drop their artifacts so cargo rebuilds them fresh.
  if [ ! -L "$stage/.forge-seed-rerun" ] && [ -f "$stage/.forge-seed-rerun" ]; then
    while IFS= read -r crate; do
      [ -n "$crate" ] || continue
      drop_crate_artifacts "$stage" "$crate"
    done < "$stage/.forge-seed-rerun"
  fi
  rm -f "$stage/.forge-seed-rerun" 2>/dev/null || true
  if ! printf '%s|%s\n' "$k" "$tmpl" | write_atomic "$stage/.forge-seed-key"; then
    remove_tree "$stage"
    STAGE_DIR=""
    printf '[cache] seed failed for %s (key %s): marker write failed\n' "$target" "$k" >&2
    lock_release "$tlock"; lock_release "$lock"
    return 0
  fi
  if [ -d "$target" ]; then
    if [ -L "$marker" ] || [ -f "$marker" ]; then rm -f "$marker" 2>/dev/null || true; fi
    if ! rmdir "$target" 2>/dev/null; then
      remove_tree "$stage"
      STAGE_DIR=""
      printf '[cache] seed failed for %s (key %s): target not empty\n' "$target" "$k" >&2
      lock_release "$tlock"; lock_release "$lock"
      return 0
    fi
  fi
  if ! mv "$stage" "$target" 2>/dev/null; then
    remove_tree "$stage"
    STAGE_DIR=""
    printf '[cache] seed failed for %s (key %s): install failed\n' "$target" "$k" >&2
    lock_release "$tlock"; lock_release "$lock"
    return 0
  fi
  STAGE_DIR=""
  write_meta "$target" "$ws" "$k"
  lock_release "$tlock"
  lock_release "$lock"
  return 0
}

# Clone a cargo target into tmp while holding cargo's own profile and
# top-level locks, so a build cannot write the source during the copy. Exit 0
# cloned, 3 no build output, 4 busy or locked (held, symlinked or unopenable
# cargo lock, or a profile/lock changed mid-copy), 6 target path missing or
# symlinked, 7 symlinked profile directory with no real build output, 2 copy
# error (per-candidate), 5 copy error caused by a global disk-full or I/O
# condition.
clone_locked_target() {
  local target="$1" tmp="$2" key="$3" ws="$4"
  python3 - "$target" "$tmp" "$key" "$ws" <<'PY'
import fcntl
import os
import subprocess
import sys

target, tmp, key, ws = sys.argv[1:5]
if os.path.islink(target) or not os.path.isdir(target):
    sys.exit(6)
lock_names = (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock")


def profile_roots(root):
    roots = []
    for name in ("debug", "release"):
        path = os.path.join(root, name)
        if os.path.isdir(path) and not os.path.islink(path):
            roots.append(path)
    try:
        names = sorted(os.listdir(root))
    except OSError:
        return roots
    for name in names:
        if name in ("debug", "release", "doc"):
            continue
        path = os.path.join(root, name)
        if not os.path.isdir(path) or os.path.islink(path):
            continue
        for profile in ("debug", "release"):
            prof = os.path.join(path, profile)
            if os.path.isdir(prof) and not os.path.islink(prof):
                roots.append(prof)
    return roots


def has_symlinked_profile(root):
    for name in ("debug", "release"):
        if os.path.islink(os.path.join(root, name)):
            return True
    try:
        names = sorted(os.listdir(root))
    except OSError:
        return False
    for name in names:
        if name in ("debug", "release", "doc"):
            continue
        path = os.path.join(root, name)
        if not os.path.isdir(path) or os.path.islink(path):
            continue
        for profile in ("debug", "release"):
            if os.path.islink(os.path.join(path, profile)):
                return True
    return False


roots = profile_roots(target)
if not any(os.path.isdir(os.path.join(r, "build")) for r in roots):
    sys.exit(7 if has_symlinked_profile(target) else 3)
held = []
lock_fds = {}
absent = set()


def try_lock(path):
    if not os.path.lexists(path):
        absent.add(path)
        return True
    if os.path.islink(path):
        return False
    try:
        fd = os.open(path, os.O_RDONLY)
    except OSError:
        return False
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        os.close(fd)
        return False
    held.append(fd)
    lock_fds[path] = fd
    return True


def lock_paths():
    paths = []
    for root in roots:
        for name in lock_names:
            paths.append(os.path.join(root, name))
    paths.append(os.path.join(target, ".cargo-lock"))
    return paths


try:
    for path in lock_paths():
        if not try_lock(path):
            sys.exit(4)
    sys.stderr.write("[cache] promoting %s for key %s (%s)\n" % (target, key, ws))
    sys.stderr.flush()
    result = subprocess.run(
        ["/bin/cp", "-cRp", target, tmp],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        env={**os.environ, "LC_ALL": "C"},
        check=False,
    )
    if result.returncode != 0:
        err = result.stderr.decode("utf-8", "replace")
        for needle in (
            "No space left on device",
            "Input/output error",
            "Disk quota exceeded",
        ):
            if needle in err:
                sys.exit(5)
        sys.exit(2)
    # Defence-in-depth: the pre-clone locks already prevent cargo writing when
    # lock files exist; this recheck catches a new profile root or a lock file
    # appearing mid-copy. There is no deterministic unit-test seam here:
    # /bin/cp is absolute and an APFS clone is near-instant.
    if profile_roots(target) != roots:
        sys.exit(4)
    for path in lock_paths():
        if path in absent:
            if os.path.lexists(path):
                sys.exit(4)
            continue
        fd = lock_fds[path]
        if os.path.islink(path):
            sys.exit(4)
        try:
            st = os.stat(path)
            fd_st = os.fstat(fd)
        except OSError:
            sys.exit(4)
        if st.st_ino != fd_st.st_ino or st.st_dev != fd_st.st_dev:
            sys.exit(4)
finally:
    for fd in held:
        try:
            os.close(fd)
        except OSError:
            pass
sys.exit(0)
PY
}

# Worktree targets recorded in cache meta for key k and workspace ws, after
# the calling target: dead worktrees first, then live ones. A meta target is
# accepted only when it is the parent/target beside the meta under the cache
# root's w/ tree and is not a symlink, its meta carries key k with keyed_at,
# and the target's key is trustworthy: a regular .forge-seed-key names k, or
# build output under a profile root was modified at or after keyed_at.
candidate_targets() {
  local root="$1" ws="$2" k="$3" own="$4"
  python3 - "$root" "$ws" "$k" "$own" <<'PY'
import glob
import math
import os
import stat
import sys

root, ws, key, own = sys.argv[1:5]


def read_meta(path):
    if os.path.islink(path) or not os.path.isfile(path):
        return None
    values = {}
    try:
        with open(path, encoding="utf-8") as f:
            for line in f:
                name, sep, value = line.rstrip("\n").partition("=")
                if not sep:
                    continue
                if name in values:
                    return None
                values[name] = value
    except (OSError, UnicodeDecodeError):
        return None
    return values


def profile_roots(root_target):
    roots = []
    for name in ("debug", "release"):
        path = os.path.join(root_target, name)
        if os.path.isdir(path) and not os.path.islink(path):
            roots.append(path)
    try:
        names = sorted(os.listdir(root_target))
    except OSError:
        return roots
    for name in names:
        if name in ("debug", "release", "doc"):
            continue
        path = os.path.join(root_target, name)
        if not os.path.isdir(path) or os.path.islink(path):
            continue
        for profile in ("debug", "release"):
            prof = os.path.join(path, profile)
            if os.path.isdir(prof) and not os.path.islink(prof):
                roots.append(prof)
    return roots


def fingerprint_newer(fp, keyed_at):
    for dirpath, _dirnames, filenames in os.walk(fp):
        for name in filenames:
            try:
                st = os.lstat(os.path.join(dirpath, name))
            except OSError:
                continue
            if st.st_mtime >= keyed_at:
                return True
    return False


def build_output_newer(root_target, keyed_at):
    for prof in profile_roots(root_target):
        paths = [prof] + [
            os.path.join(prof, name)
            for name in ("build", "deps", ".fingerprint", "incremental")
        ]
        for path in paths:
            try:
                st = os.lstat(path)
            except OSError:
                continue
            if stat.S_ISDIR(st.st_mode) and st.st_mtime >= keyed_at:
                return True
        fp = os.path.join(prof, ".fingerprint")
        if os.path.isdir(fp) and not os.path.islink(fp):
            if fingerprint_newer(fp, keyed_at):
                return True
        build_dir = os.path.join(prof, "build")
        try:
            packages = sorted(os.listdir(build_dir))
        except OSError:
            packages = []
        for pkg in packages:
            pkg_dir = os.path.join(build_dir, pkg)
            if not os.path.isdir(pkg_dir) or os.path.islink(pkg_dir):
                continue
            try:
                hashes = sorted(os.listdir(pkg_dir))
            except OSError:
                continue
            for digest in hashes:
                fp = os.path.join(pkg_dir, digest, "fingerprint")
                if os.path.isdir(fp) and not os.path.islink(fp):
                    if fingerprint_newer(fp, keyed_at):
                        return True
    return False


def target_trusted(target, keyed_at):
    marker = os.path.join(target, ".forge-seed-key")
    if not os.path.islink(marker) and os.path.isfile(marker):
        try:
            with open(marker, "rb") as f:
                first = f.read().split(b"|", 1)[0].decode("utf-8", "replace")
        except OSError:
            first = ""
        if first == key:
            return True
    return build_output_newer(target, keyed_at)


entries = []
seen = {own} if own else set()
real_root = os.path.realpath(root)
escaped_root = glob.escape(root)
for meta in sorted(glob.glob(os.path.join(escaped_root, "w", "*", "meta"))) + sorted(
    glob.glob(os.path.join(escaped_root, "w", "*", "shell", "meta"))
):
    values = read_meta(meta)
    if not values:
        continue
    if values.get("key") != key or values.get("workspace", "root") != ws:
        continue
    try:
        keyed_at = float(values.get("keyed_at", ""))
    except ValueError:
        continue
    if not math.isfinite(keyed_at) or keyed_at <= 0:
        continue
    parent = os.path.dirname(meta)
    target = values.get("target", "")
    if not target or target != os.path.join(parent, "target"):
        continue
    if os.path.islink(parent) or os.path.islink(target) or not os.path.isdir(target):
        continue
    real_parent = os.path.realpath(parent)
    if not real_parent.startswith(os.path.join(real_root, "w") + os.sep):
        continue
    if not target_trusted(target, keyed_at):
        continue
    if target in seen:
        continue
    seen.add(target)
    worktree = values.get("worktree", "")
    dead = 0 if worktree and not os.path.isdir(worktree) else 1
    try:
        created = int(values.get("created", "0"))
    except ValueError:
        created = 0
    entries.append((dead, -created, target))
entries.sort()
for _, _, target in entries:
    if "\n" not in target:
        sys.stdout.write(target + "\n")
PY
}

# Promote any idle target with a build/ dir (a partial or failed build
# included) to the template slot for the calling tree's template key: the
# caller's own target is tried first only when it is this workspace's
# cache-root target and its recorded key is trusted (see target_trusted_for),
# then trusted same-workspace cached targets, dead worktrees first.
# The copy is cloned under cargo's profile locks, stripped so the template
# never holds path-package units and installed; the source target is
# untouched. The first promoter wins; an existing directory without
# relocation metadata is not a usable template and is replaced.
promote_with_key() {
  local ws="${1:-}" k="${2:-}" own="${3:-}" mode="${4:-}"
  local root tmpl lock top src names rc copy_failures=0
  if in_ci || [ "$(uname -s)" != "Darwin" ]; then return 0; fi
  ws=$(ws_of "$ws")
  top=$(repo_top) || return 0
  root=$(cache_root)
  if [ -z "$k" ]; then
    k=$(template_key "$ws") || {
      printf '[cache] promote skipped: cannot compute template key for workspace %s\n' "$ws" >&2
      return 0
    }
  fi
  ensure_root >/dev/null || return 0
  tmpl="$root/t/$k"
  if [ -L "$tmpl" ]; then
    printf '[cache] promote skipped for key %s: template path is a symlink\n' "$k" >&2
    return 0
  fi
  if template_usable "$tmpl"; then return 0; fi
  names=$(workspace_names "$top") || {
    printf '[cache] promote skipped for key %s: cannot read workspace metadata\n' "$k" >&2
    return 0
  }
  [ -n "$own" ] || own=$(target_dir "$ws") || own=""
  if ! mkdir -p "$root/t"; then
    printf '[cache] promote skipped for key %s: cannot create template directory\n' "$k" >&2
    return 0
  fi
  lock="$root/t/.lock.$k"
  if [ "$mode" = "nonblock" ]; then
    if ! lock_try_acquire "$lock"; then
      printf '[cache] promote skipped for key %s: template lock busy\n' "$k" >&2
      return 0
    fi
  elif ! lock_acquire "$lock"; then
    printf '[cache] promote skipped for key %s: template lock busy\n' "$k" >&2
    return 0
  fi
  if [ -L "$tmpl" ]; then
    printf '[cache] promote skipped for key %s: template path is a symlink\n' "$k" >&2
    lock_release "$lock"
    return 0
  fi
  if template_usable "$tmpl"; then lock_release "$lock"; return 0; fi
  if [ -e "$tmpl" ]; then
    remove_tree "$tmpl" || true
    if [ -e "$tmpl" ] || [ -L "$tmpl" ]; then
      printf '[cache] promote skipped for key %s: cannot remove stale template\n' "$k" >&2
      lock_release "$lock"
      return 0
    fi
  fi
  if [ -n "$own" ] && [ "$(cache_target_ws "$own")" = "$ws" ] && target_trusted_for "$own" "$k"; then
    try_promote_target "$own" "$tmpl" "$k" "$ws" "$names"
    rc=$?
    if [ "$rc" -eq 0 ]; then lock_release "$lock"; return 0; fi
    if [ "$rc" -eq 2 ]; then lock_release "$lock"; return 0; fi
    if [ "$rc" -eq 1 ]; then copy_failures=0; fi
    if [ "$rc" -eq 3 ]; then
      copy_failures=$((copy_failures + 1))
      if [ "$copy_failures" -ge 2 ]; then
        printf '[cache] promote failed for key %s: %d copy failures in a row; stopping\n' "$k" "$copy_failures" >&2
        lock_release "$lock"
        return 0
      fi
    fi
  fi
  while IFS= read -r src; do
    [ -n "$src" ] || continue
    try_promote_target "$src" "$tmpl" "$k" "$ws" "$names"
    rc=$?
    if [ "$rc" -eq 0 ]; then lock_release "$lock"; return 0; fi
    if [ "$rc" -eq 2 ]; then lock_release "$lock"; return 0; fi
    if [ "$rc" -eq 1 ]; then copy_failures=0; fi
    if [ "$rc" -eq 3 ]; then
      copy_failures=$((copy_failures + 1))
      if [ "$copy_failures" -ge 2 ]; then
        printf '[cache] promote failed for key %s: %d copy failures in a row; stopping\n' "$k" "$copy_failures" >&2
        lock_release "$lock"
        return 0
      fi
    fi
  done < <(candidate_targets "$root" "$ws" "$k" "$own")
  lock_release "$lock"
  return 0
}

# 0 promoted, 1 per-candidate skip (busy or not promotable), 3 copy failure
# (per-candidate, capped by the caller), 2 global failure (strip, record,
# install or a disk-full/I/O copy failure) that ends the candidate loop.
try_promote_target() {
  local src="$1" tmpl="$2" k="$3" ws="$4" names="$5"
  local root tmp rc
  root=$(cache_root)
  tmp="$root/t/.tmp.$k.$$"
  remove_tree "$tmp"
  STAGE_DIR="$tmp"
  clone_locked_target "$src" "$tmp" "$k" "$ws"
  rc=$?
  if [ "$rc" -eq 3 ]; then
    remove_tree "$tmp"
    STAGE_DIR=""
    printf '[cache] promote skipped: no build output in %s (key %s)\n' "$src" "$k" >&2
    return 1
  fi
  if [ "$rc" -eq 4 ]; then
    remove_tree "$tmp"
    STAGE_DIR=""
    printf '[cache] promote skipped: %s is busy or locked (key %s)\n' "$src" "$k" >&2
    return 1
  fi
  if [ "$rc" -eq 2 ]; then
    remove_tree "$tmp"
    STAGE_DIR=""
    printf '[cache] promote skipped: copy failed for %s (key %s)\n' "$src" "$k" >&2
    return 3
  fi
  if [ "$rc" -eq 5 ]; then
    remove_tree "$tmp"
    STAGE_DIR=""
    printf '[cache] promote failed for %s (key %s): copy failed: disk full or I/O error\n' "$src" "$k" >&2
    return 2
  fi
  if [ "$rc" -eq 6 ]; then
    remove_tree "$tmp"
    STAGE_DIR=""
    printf '[cache] promote skipped: %s is missing or symlinked (key %s)\n' "$src" "$k" >&2
    return 1
  fi
  if [ "$rc" -eq 7 ]; then
    remove_tree "$tmp"
    STAGE_DIR=""
    printf '[cache] promote skipped: %s has a symlinked profile directory (key %s)\n' "$src" "$k" >&2
    return 1
  fi
  if [ "$rc" -ne 0 ]; then
    remove_tree "$tmp"
    STAGE_DIR=""
    printf '[cache] promote skipped: could not clone %s (key %s, status %s)\n' "$src" "$k" "$rc" >&2
    return 1
  fi
  if ! strip_with_names "$names" "$tmp"; then
    remove_tree "$tmp"
    STAGE_DIR=""
    printf '[cache] promote failed for %s (key %s): strip failed\n' "$src" "$k" >&2
    return 2
  fi
  if ! record_template_paths "$tmp" "$(abs_target "$src")"; then
    remove_tree "$tmp"
    STAGE_DIR=""
    printf '[cache] promote failed for %s (key %s): record failed\n' "$src" "$k" >&2
    return 2
  fi
  if mv "$tmp" "$tmpl" 2>/dev/null; then
    STAGE_DIR=""
    printf '[cache] template promoted for key %s (%s)\n' "$k" "$ws" >&2
    return 0
  fi
  remove_tree "$tmp"
  STAGE_DIR=""
  printf '[cache] promote failed for %s (key %s): install failed\n' "$src" "$k" >&2
  return 2
}

promote() {
  local target="${1:-}" ws="${2:-}" k
  if in_ci || [ "$(uname -s)" != "Darwin" ]; then return 0; fi
  ws=$(ws_of "$ws")
  k=$(template_key "$ws") || {
    printf '[cache] promote skipped: cannot compute template key for workspace %s\n' "$ws" >&2
    return 0
  }
  promote_with_key "$ws" "$k" "$target"
}

shell_env() {
  if in_ci || [ "$(uname -s)" != "Darwin" ]; then return 0; fi
  local ws root td k wrapper tmpl abs_td
  ws=$(ws_of "${1:-}")
  root=$(cache_root)
  ensure_root >/dev/null || return 0
  if [ ! -w "$root" ]; then
    printf '[cache] shell-env skipped: cache root %s is not writable\n' "$root" >&2
    return 0
  fi
  td=$(target_dir "$ws") || td=""
  if [ -z "$td" ]; then
    printf '[cache] shell-env skipped: cannot resolve target dir for workspace %s\n' "$ws" >&2
    return 0
  fi
  k=$(template_key "$ws") || {
    printf '[cache] shell-env: cannot compute template key for workspace %s\n' "$ws" >&2
    k=""
  }
  write_meta "$td" "$ws" "${k:-}"
  if [ -n "$k" ]; then
    tmpl="$root/t/$k"
    if ! template_usable "$tmpl"; then
      promote_with_key "$ws" "$k" "$td" nonblock
    fi
    seed "$td" "$ws" "$k"
  fi
  wrapper=$(resolved_wrapper) || wrapper=""
  abs_td=$(abs_target "$td")
  printf 'export FORGE_CHECK_CACHE_WS=%q\n' "$ws"
  printf 'export CARGO_TARGET_DIR=%q\n' "$td"
  printf 'export RUSTFLAGS=%q\n' "$RUSTFLAGS"
  if [ -n "$abs_td" ]; then
    case "$abs_td" in
      *:*) ;;
      *) printf 'export SCCACHE_BASEDIRS=%q\n' "$abs_td" ;;
    esac
  fi
  if [ -n "$wrapper" ]; then
    printf 'export RUSTC_WRAPPER=%q\n' "$wrapper"
  fi
}

# Staging path for gc: under t/ with a .tmp. prefix so the template and status
# loops skip it, unique per invocation (pid + a hash of the original path). A
# retried gc for the same path uses a fresh staging path; the stale sweep
# reclaims any leftover older than a day.
gc_stage_path() {
  local root="$1" path="$2"
  printf '%s/t/.tmp.gc.%s.%s\n' "$root" "$$" "$(printf '%s' "$path" | sha256_stdin | cut -c1-12)"
}

gc() {
  local dry="${1:-}" root w meta worktree key keys k m rk held_keys busy sz total max_gb n nm_keep d nm_root parent_canon w_root dparent dbase label t reference cur_root cur_shell keys_unknown cur t tlock pid token stage staged tname
  root=$(cache_root)
  if [ ! -e "$root" ] && [ ! -L "$root" ]; then echo "[cache] nothing to reclaim ($root absent)"; return 0; fi
  if ! ensure_root >/dev/null 2>&1; then
    echo "[cache] nothing to reclaim ($root unsafe)"
    return 0
  fi
  w_root=$(cd "$root/w" 2>/dev/null && pwd -P) || w_root=""
  # Dead worktree targets: leaves first (w/<hash>/shell), then w/<hash>. An
  # entry whose parent canonicalizes outside the canonical root w/ is skipped,
  # so a symlinked w/<hash> or w/<hash>/shell cannot reach an outside tree.
  for w in "$root"/w/*/* "$root"/w/*; do
    [ -d "$w" ] || continue
    [ -L "$w" ] && continue
    [ -n "$w_root" ] || continue
    dparent=$(cd "$(dirname "$w")" 2>/dev/null && pwd -P) || continue
    case "$dparent/$(basename "$w")" in
      "$w_root"/*) ;;
      *) continue ;;
    esac
    meta="$w/meta"
    [ -f "$meta" ] || continue
    worktree=$(sed -n 's/^worktree=//p' "$meta" | head -1)
    [ -n "$worktree" ] || continue
    [ -d "$worktree" ] && continue
    # Every key the target subtree was built under: the target's own meta and
    # any nested workspace meta (a parent w/<hash> holds a shell leaf).
    keys=""
    for m in "$meta" "$w"/*/meta; do
      [ -f "$m" ] || continue
      key=$(sed -n 's/^key=//p' "$m" | head -1)
      case "$key" in
        ''|*[!0-9a-f]*) continue ;;
      esac
      [ "${#key}" -eq 16 ] || continue
      case "
$keys" in *"
$key
"*) continue ;; esac
      keys="${keys}${key}
"
    done
    if [ "$dry" = "--dry-run" ]; then
      busy=0
      while IFS= read -r key; do
        [ -n "$key" ] || continue
        if lock_live_held "$root/t/.lock.$key"; then busy=1; break; fi
      done <<EOF
$keys
EOF
      if [ "$busy" -eq 1 ]; then
        printf '[gc] would keep dead worktree target %s (promotion running)\n' "$w"
        continue
      fi
      sz=$(du -sk "$w/target" 2>/dev/null | awk '{print $1}')
      printf '[gc] would remove dead worktree target %s (%s KB) for %s\n' "$w" "${sz:-0}" "$worktree"
    else
      stage=$(gc_stage_path "$root" "$w")
      remove_tree "$stage"
      # A dead target is still a promotion candidate; hold every key lock it
      # could be promoted under so a promotion never reads a target being
      # removed, and skip it while any promotion holds one. Once the locks are
      # held the target is renamed out of w/ atomically, then the locks are
      # released before the slow du and delete so a seed or promotion is not
      # stalled behind them.
      busy=0
      held_keys=""
      while IFS= read -r key; do
        [ -n "$key" ] || continue
        if lock_try_acquire "$root/t/.lock.$key"; then
          held_keys="${held_keys}${key}
"
        else
          busy=1
          break
        fi
      done <<EOF
$keys
EOF
      if [ "$busy" -eq 1 ]; then
        while IFS= read -r rk; do
          [ -n "$rk" ] || continue
          lock_release "$root/t/.lock.$rk"
        done <<EOF
$held_keys
EOF
        printf '[gc] kept dead worktree target %s (promotion running)\n' "$w"
        continue
      fi
      staged=0
      if [ -d "$w" ] && [ ! -L "$w" ] && mv "$w" "$stage" 2>/dev/null; then
        staged=1
      fi
      while IFS= read -r rk; do
        [ -n "$rk" ] || continue
        lock_release "$root/t/.lock.$rk"
      done <<EOF
$held_keys
EOF
      [ "$staged" -eq 1 ] || continue
      sz=$(du -sk "$stage/target" 2>/dev/null | awk '{print $1}')
      if remove_tree "$stage"; then
        printf '[gc] removed dead worktree target %s (%s KB)\n' "$w" "${sz:-0}"
      else
        printf '[gc] could not remove dead worktree target %s: leftover at %s\n' "$w" "$stage" >&2
      fi
    fi
  done
  # Result markers older than 14 days (mtime +13, age >= 14 full days).
  find "$root/results" -name '*.ok' -type f -mtime +13 2>/dev/null | while IFS= read -r f; do
    if [ "$dry" = "--dry-run" ]; then
      echo "[gc] would remove expired result $f"
    else
      rm -f "$f" && echo "[gc] removed expired result $f"
    fi
  done
  cur_root=$(template_key root 2>/dev/null || true)
  cur_shell=$(template_key shell 2>/dev/null || true)
  keys_unknown=0
  if [ -z "$cur_root" ] || [ -z "$cur_shell" ]; then
    keys_unknown=1
    printf '[cache] gc skipped unreferenced-template sweep: cannot compute current template keys\n' >&2
  fi
  for t in "$root"/t/*; do
    [ "$keys_unknown" -eq 0 ] || break
    [ -d "$t" ] || continue
    [ -L "$t" ] && continue
    tname=$(basename "$t")
    case "$tname" in .tmp.*|.lock.*) continue ;; esac
    [ "$tname" = "$cur_root" ] && continue
    [ "$tname" = "$cur_shell" ] && continue
    tlock="$root/t/.lock.$tname"
    referenced=0
    for w in "$root"/w/* "$root"/w/*/*; do
      [ -f "$w/meta" ] || continue
      worktree=$(sed -n 's/^worktree=//p' "$w/meta" | head -1)
      [ -n "$worktree" ] || continue
      [ -d "$worktree" ] || continue
      [ -L "$w/target/.forge-seed-key" ] && continue
      [ -f "$w/target/.forge-seed-key" ] || continue
      if [ "$(cut -d'|' -f1 "$w/target/.forge-seed-key")" = "$tname" ]; then referenced=1; break; fi
    done
    [ "$referenced" -eq 1 ] && continue
    if [ "$dry" = "--dry-run" ]; then
      if [ -L "$tlock" ] || { [ -e "$tlock" ] && [ ! -d "$tlock" ]; }; then
        printf '[gc] would keep unreferenced template %s (lock path is not a usable lock directory)\n' "$t"
        continue
      fi
      if lock_live_held "$tlock"; then
        printf '[gc] would keep unreferenced template %s (promotion running)\n' "$t"
        continue
      fi
      sz=$(du -sk "$t" 2>/dev/null | awk '{print $1}')
      printf '[gc] would remove unreferenced template %s (%s KB; current keys %s %s)\n' "$t" "${sz:-0}" "$cur_root" "$cur_shell"
      continue
    fi
    stage=$(gc_stage_path "$root" "$t")
    remove_tree "$stage"
    if [ -L "$tlock" ] || { [ -e "$tlock" ] && [ ! -d "$tlock" ]; }; then
      printf '[gc] kept unreferenced template %s (lock path is not a usable lock directory)\n' "$t"
      continue
    fi
    if ! lock_try_acquire "$tlock"; then
      printf '[gc] kept unreferenced template %s (promotion running)\n' "$t"
      continue
    fi
    # Re-check under the key lock: the template may have gone or gained a
    # reference while the lock was being acquired. Then rename it out of t/
    # and release the lock before the slow du and delete.
    if [ ! -d "$t" ] || [ -L "$t" ]; then
      lock_release "$tlock"
      continue
    fi
    referenced=0
    for w in "$root"/w/* "$root"/w/*/*; do
      [ -f "$w/meta" ] || continue
      worktree=$(sed -n 's/^worktree=//p' "$w/meta" | head -1)
      [ -n "$worktree" ] || continue
      [ -d "$worktree" ] || continue
      [ -L "$w/target/.forge-seed-key" ] && continue
      [ -f "$w/target/.forge-seed-key" ] || continue
      if [ "$(cut -d'|' -f1 "$w/target/.forge-seed-key")" = "$tname" ]; then referenced=1; break; fi
    done
    if [ "$referenced" -eq 1 ]; then
      lock_release "$tlock"
      continue
    fi
    staged=0
    if mv "$t" "$stage" 2>/dev/null; then staged=1; fi
    lock_release "$tlock"
    [ "$staged" -eq 1 ] || continue
    sz=$(du -sk "$stage" 2>/dev/null | awk '{print $1}')
    if remove_tree "$stage"; then
      printf '[gc] removed unreferenced template %s (%s KB)\n' "$t" "${sz:-0}"
    else
      printf '[gc] could not remove unreferenced template %s: leftover at %s\n' "$t" "$stage" >&2
    fi
  done
  # Stale staging dirs and lock-reclaim leftovers older than one day (mtime
  # +0, age >= one full day), skipped when symlinked. Staging dirs come from
  # a promote, seed, gc rename or client npm copy killed mid-copy: t/.tmp.*,
  # nm/.tmp.*, w/*/.seed.*, w/*/*/.seed.*. Lock-reclaim leftovers come from an
  # interrupted lock reclaim or seed lock: t/.lock.*.reclaim,
  # t/.lock.*.stale.*, w/*/.lock.reclaim, w/*/.lock.stale.*,
  # w/*/.lock.reclaim.stale.*, w/*/*/.lock.reclaim, w/*/*/.lock.stale.*,
  # w/*/*/.lock.reclaim.stale.*. Sweep entries under w/ are skipped when
  # their parent directory canonicalizes outside the canonical root w/, so a
  # symlinked w/<hash> or w/<hash>/shell cannot reach an outside directory.
  for d in "$root"/t/.tmp.* "$root"/nm/.tmp.* "$root"/w/*/.seed.* "$root"/w/*/*/.seed.* \
           "$root"/t/.lock.*.stale.* "$root"/t/.lock.*.reclaim \
           "$root"/w/*/.lock.reclaim "$root"/w/*/.lock.stale.* \
           "$root"/w/*/.lock.reclaim.stale.* \
           "$root"/w/*/*/.lock.reclaim "$root"/w/*/*/.lock.stale.* \
           "$root"/w/*/*/.lock.reclaim.stale.*; do
    [ -L "$d" ] && continue
    [ -d "$d" ] || continue
    case "$d" in
      "$root"/w/*)
        [ -n "$w_root" ] || continue
        dparent=$(cd "$(dirname "$d")" 2>/dev/null && pwd -P) || continue
        case "$dparent/$(basename "$d")" in
          "$w_root"/*) ;;
          *) continue ;;
        esac
        ;;
    esac
    [ -n "$(find "$d" -prune -mtime +0 -print 2>/dev/null)" ] || continue
    dbase=$(basename "$d")
    case "$dbase" in
      .lock.*) label="stale lock leftover" ;;
      *) label="stale staging dir" ;;
    esac
    if [ "$dry" = "--dry-run" ]; then
      echo "[gc] would remove $label $d"
    else
      if remove_tree "$d"; then
        echo "[gc] removed $label $d"
      else
        printf '[gc] could not remove %s %s: leftover at %s\n' "$label" "$d" "$d" >&2
      fi
    fi
  done
  # node_modules templates: keep the newest two, drop the rest (rebuildable by npm ci).
  nm_keep=2
  if [ -d "$root/nm" ] && [ ! -L "$root/nm" ]; then
    nm_root=$(cd "$root/nm" 2>/dev/null && pwd -P) || nm_root=""
    if [ -n "$nm_root" ]; then
      while IFS= read -r -d '' n; do
        [ -n "$n" ] || continue
        [ -L "$n" ] && continue
        [ -d "$n" ] || continue
        case "$(basename "$n")" in
          .tmp.*|.lock.*) continue ;;
        esac
        parent_canon=$(cd "$(dirname "$n")" 2>/dev/null && pwd -P) || continue
        case "$parent_canon/$(basename "$n")" in
          "$nm_root"/*) ;;
          *) continue ;;
        esac
        sz=$(du -sk "$n" 2>/dev/null | awk '{print $1}')
        if [ "$dry" = "--dry-run" ]; then
          printf '[gc] would remove unreferenced node_modules template %s (%s KB)\n' "$n" "${sz:-0}"
        else
          if remove_tree "$n"; then
            printf '[gc] removed unreferenced node_modules template %s (%s KB)\n' "$n" "${sz:-0}"
          else
            printf '[gc] could not remove unreferenced node_modules template %s: leftover at %s\n' "$n" "$n" >&2
          fi
        fi
      done < <(python3 - "$nm_root" "$nm_keep" <<'PY'
import os
import stat
import sys

root = sys.argv[1]
keep = int(sys.argv[2])
entries = []
try:
    names = os.listdir(root)
except OSError:
    names = []
for name in names:
    if name.startswith("."):
        continue
    path = os.path.join(root, name)
    try:
        st = os.lstat(path)
    except OSError:
        continue
    if stat.S_ISDIR(st.st_mode):
        entries.append((st.st_mtime, name))
entries.sort(reverse=True)
for _, name in entries[keep:]:
    sys.stdout.write(os.path.join(root, name) + "\0")
PY
      )
    fi
  fi
  max_gb="${FORGE_CHECK_CACHE_MAX_GB:-25}"
  case "$max_gb" in ''|*[!0-9]*) max_gb=25 ;; esac
  total=$(du -sk "$root" 2>/dev/null | awk '{print $1}')
  if [ "$total" -gt $((max_gb * 1024 * 1024)) ]; then
    {
      echo "[cache] over FORGE_CHECK_CACHE_MAX_GB=${max_gb}: $((total / 1024 / 1024)) GB in $root; live worktree targets are never removed - end those worktrees or raise the cap"
      for w in "$root"/w/* "$root"/w/*/*; do
        [ -d "$w" ] || continue
        [ -f "$w/meta" ] || continue
        worktree=$(sed -n 's/^worktree=//p' "$w/meta" | head -1)
        [ -n "$worktree" ] || continue
        [ -d "$worktree" ] || continue
        sz=$(du -sk "$w/target" 2>/dev/null | awk '{print $1}')
        printf '[cache] held by live worktree target %s (%s KB) worktree=%s\n' "$w/target" "${sz:-0}" "$worktree"
      done
      if [ "$keys_unknown" -eq 0 ]; then
        for t in "$root"/t/*; do
          [ -d "$t" ] || continue
          [ -L "$t" ] && continue
          n=$(basename "$t")
          [ "$n" = "$cur_root" ] || [ "$n" = "$cur_shell" ] || continue
          sz=$(du -sk "$t" 2>/dev/null | awk '{print $1}')
          printf '[cache] held by current-key template %s (%s KB)\n' "$t" "${sz:-0}"
        done
      fi
    } >&2
    return 1
  fi
  return 0
}

status() {
  local root k_root k_shell t w n max_gb total_kb ws
  root=$(cache_root)
  k_root=$(template_key root 2>/dev/null || true)
  k_shell=$(template_key shell 2>/dev/null || true)
  max_gb="${FORGE_CHECK_CACHE_MAX_GB:-25}"
  case "$max_gb" in ''|*[!0-9]*) max_gb=25 ;; esac
  echo "cache root: $root (cap ${max_gb} GB)"
  if [ ! -e "$root" ] && [ ! -L "$root" ]; then echo "  (absent)"; return 0; fi
  if ! ensure_root >/dev/null 2>&1; then echo "  (unsafe)"; return 0; fi
  total_kb=$(du -sk "$root" 2>/dev/null | awk '{print $1}')
  printf '  total: %s MB\n' "$((total_kb / 1024))"
  echo "template key (root): ${k_root:-unknown}"
  echo "template key (shell): ${k_shell:-unknown}"
  for t in "$root"/t/*; do
    [ -d "$t" ] || continue
    case "$(basename "$t")" in .tmp.*|.lock.*) continue ;; esac
    printf '  template %s (%s)\n' "$(basename "$t")" "$(du -sh "$t" 2>/dev/null | awk '{print $1}')"
  done
  for w in "$root"/w/* "$root"/w/*/*; do
    [ -d "$w" ] || continue
    [ -f "$w/meta" ] || continue
    ws=$(sed -n 's/^workspace=//p' "$w/meta" | head -1)
    printf '  worktree target %s (%s) ws=%s %s\n' "$w" \
      "$(du -sh "$w/target" 2>/dev/null | awk '{print $1}')" \
      "${ws:-root}" "$(sed -n 's/^worktree=//p' "$w/meta" | head -1)"
  done
  for n in "$root"/nm/*; do
    [ -d "$n" ] || continue
    printf '  node_modules %s (%s)\n' "$(basename "$n")" "$(du -sh "$n" 2>/dev/null | awk '{print $1}')"
  done
  find "$root/results" -name '*.ok' 2>/dev/null | wc -l | awk '{print "  result markers: "$1}'
}

cmd="${1:-}"
shift 2>/dev/null || true
case "$cmd" in
  root) cache_root ;;
  ensure-root) if ensure_root >/dev/null; then cache_root; else exit 1; fi ;;
  key) template_key "${1:-}" ;;
  target-dir) target_dir "${1:-}" ;;
  shell-env) shell_env "${1:-}" ;;
  seed) seed "${1:-}" "${2:-}" "${3:-}" ;;
  promote) promote "${1:-}" "${2:-}" ;;
  fingerprint) fingerprint "$@" ;;
  gc) gc "${1:-}" ;;
  status) status ;;
  clean-strip) clean_strip "${1:-}" "${2:-}" ;;
  *) echo "usage: check_cache.sh {root|ensure-root|key|target-dir|shell-env|seed|promote|fingerprint|gc|status}" >&2; exit 2 ;;
esac
