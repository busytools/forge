#!/usr/bin/env bash
# content-keyed local cache for the per-worktree checks.
#
#   check_cache.sh root                       print the cache root
#   check_cache.sh key [root|shell]           print the template key for this tree
#   check_cache.sh target-dir [root|shell]    print the default per-worktree target dir
#   check_cache.sh shell-env [root|shell]     print `export ...` lines for eval; seeds
#   check_cache.sh seed [target] [ws]         seed an absent/empty target from the template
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
# Nothing here runs in CI (GITHUB_ACTIONS=true or CI=true) and nothing changes
# a non-Darwin host: recipes are no-ops there and cargo uses its default target
# directory exactly as before.
set -u
# The default cache root lives under /private/tmp, which is world-readable:
# nothing this script creates there may be readable by another user.
umask 077

# A fingerprint temp file must not survive an interrupt.
FP_TMP_FILE=""
cleanup_fp_tmp() {
  if [ -n "${FP_TMP_FILE:-}" ]; then rm -f "$FP_TMP_FILE"; FP_TMP_FILE=""; fi
}
trap cleanup_fp_tmp EXIT
trap 'cleanup_fp_tmp; exit 130' INT
trap 'cleanup_fp_tmp; exit 143' TERM

SCHEME="v3"

# Every converted cargo recipe compiles with RUSTFLAGS="-D warnings", CI's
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
  if [ -n "${FORGE_CHECK_CACHE:-}" ]; then printf '%s\n' "$FORGE_CHECK_CACHE"; return 0; fi
  if [ "$(uname -s)" = "Darwin" ]; then printf '/private/tmp/forge-cache\n'
  else printf '%s/forge-check-cache\n' "${XDG_CACHE_HOME:-$HOME/.cache}"; fi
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

# The template key: every input a template's contents depend on. A worktree
# whose key matches the template may reuse its dependency and native
# build-script outputs; anything else builds cold and promotes its own.
# A failed tool or git stage fails the whole key rather than hashing partial
# input, so callers see no key and degrade to no cache.
template_key() {
  local top ws out
  top=$(repo_top) || return 1
  ws=$(ws_of "${1:-}")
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
        "$rustc_v" "$cargo_v" "${RUSTC_WRAPPER:-}" "$RUSTFLAGS" \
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

# An atomic mkdir lock with a dead-owner reclaim. The holder writes its pid;
# a waiter that finds a dead holder, or an empty-pid lock older than the
# grace window, atomically renames the stale directory to a private name and
# deletes it, verifying the pid after the rename so a fresh lock that raced
# in is restored rather than removed. A waiter that cannot get the lock
# within ~120 s gives up and lets the caller proceed unseeded - a missing
# template costs time, never correctness.
LOCK_GRACE_SECONDS=5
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

# Absolute spelling of a path, preserving a symlinked spelling as cargo saw
# it in CARGO_TARGET_DIR (cargo embeds the literal value it was given).
abs_target() {
  case "$1" in
    /*) printf '%s\n' "$1" ;;
    *) printf '%s/%s\n' "$(pwd)" "$1" ;;
  esac
}

# Record the promoter's target path in the template and the files that
# reference it. Build-script outputs, dep-info files and generated build trees
# carry absolute paths; a seed rewrites the text references to its own target
# and records binary references with their owning crate so an equal-length seed
# can byte-replace them in place and a length mismatch can rerun those crates
# from .forge-template-rerun. The metadata files stay in the template and are
# removed from a seeded target.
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

# Record a cache-root worktree target for gc. Only targets under the root's
# w/ tree are recorded: a caller-set CARGO_TARGET_DIR elsewhere is not gc's.
# Written even when no template exists yet, because the first cold target is
# the largest one a dead worktree can leave behind.
write_meta() {
  local target="$1" ws="${2:-root}" top root parent tmp
  root=$(cache_root)
  case "$target" in
    "$root"/w/*/target|"$root"/w/*/*/target) ;;
    *) return 0 ;;
  esac
  top=$(repo_top) || return 0
  parent=$(dirname "$target")
  mkdir -p "$parent" 2>/dev/null || return 0
  tmp=$(mktemp "$parent/.meta.XXXXXX" 2>/dev/null) || return 0
  {
    printf 'worktree=%s\n' "$top"
    printf 'workspace=%s\n' "$ws"
    printf 'target=%s\n' "$target"
    printf 'created=%s\n' "$(date +%s)"
    if [ ! -L "$target/.forge-seed-key" ] && [ -f "$target/.forge-seed-key" ]; then
      printf 'template=%s\n' "$(cut -d'|' -f2 "$target/.forge-seed-key")"
    fi
  } > "$tmp" 2>/dev/null || { rm -f "$tmp"; return 0; }
  mv -f "$tmp" "$parent/meta" 2>/dev/null || rm -f "$tmp"
  return 0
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
clean_strip() {
  local target="$1" top="$2" names roots docs
  names=$(
    {
      ( cd "$top" && cargo metadata --format-version 1 --locked 2>/dev/null ) || true
      ( cd "$top" && cargo metadata --format-version 1 --locked \
          --manifest-path client/src-tauri/Cargo.toml 2>/dev/null ) || true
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
print("\n".join(sorted(names)))
'
  )
  [ -n "$names" ] || return 1
  roots=$(profile_roots "$target")
  docs=$(doc_roots "$target")
  python3 - "$roots" "$docs" "$names" <<'PY'
import os
import re
import sys

roots = [p for p in sys.argv[1].split("\n") if p]
docs = [p for p in sys.argv[2].split("\n") if p]
names = [n for n in sys.argv[3].split("\n") if n]


def remove(path):
    if os.path.islink(path) or os.path.isfile(path):
        try:
            os.unlink(path)
        except OSError:
            pass
        return
    if not os.path.isdir(path):
        return
    for dirpath, dirnames, filenames in os.walk(path, topdown=False):
        for name in filenames:
            try:
                os.unlink(os.path.join(dirpath, name))
            except OSError:
                pass
        for name in dirnames:
            full = os.path.join(dirpath, name)
            try:
                if os.path.islink(full):
                    os.unlink(full)
                else:
                    os.rmdir(full)
            except OSError:
                pass
    try:
        os.rmdir(path)
    except OSError:
        pass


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
    except OSError:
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
PY
  return 0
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
  local old_src new_src old_len new_len drop_rerun
  if in_ci || [ "$(uname -s)" != "Darwin" ]; then return 0; fi
  ws=$(ws_of "${2:-}")
  top=$(repo_top) || return 0
  target="${target:-$(target_dir "$ws")}"
  [ -n "$target" ] || return 0
  root=$(cache_root)
  ensure_root >/dev/null 2>&1 || return 0
  write_meta "$target" "$ws"
  k=$(template_key "$ws") || return 0
  marker="$target/.forge-seed-key"
  if [ ! -L "$marker" ] && [ -f "$marker" ] && [ "$(cut -d'|' -f1 "$marker")" = "$k" ]; then return 0; fi
  # Never overwrite a real warm target that was built without a seed.
  if target_has_files "$target"; then return 0; fi
  tmpl="$root/t/$k"
  if ! template_usable "$tmpl"; then return 0; fi
  parent=$(dirname "$target")
  mkdir -p "$parent" || return 0
  # Serialize seeds of one target: `just check` runs four groups that each
  # eval shell-env, and cargo must not start on a half-cloned directory.
  lock="$parent/.lock"
  lock_acquire "$lock" || return 0
  # Hold the template's key lock across the copy so gc skips it while a seed
  # is reading it, and re-check the template once the lock is held.
  tlock="$root/t/.lock.$k"
  if ! lock_acquire "$tlock"; then lock_release "$lock"; return 0; fi
  if ! template_usable "$tmpl"; then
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
  find "$stage" -depth -delete 2>/dev/null || true
  if ! /bin/cp -cRp "$tmpl" "$stage"; then
    find "$stage" -depth -delete 2>/dev/null || true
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
    find "$stage" -depth -delete 2>/dev/null || true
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
    find "$stage" -depth -delete 2>/dev/null || true
    lock_release "$tlock"; lock_release "$lock"
    return 0
  fi
  if [ -d "$target" ]; then
    if [ -L "$marker" ] || [ -f "$marker" ]; then rm -f "$marker" 2>/dev/null || true; fi
    if ! rmdir "$target" 2>/dev/null; then
      find "$stage" -depth -delete 2>/dev/null || true
      lock_release "$tlock"; lock_release "$lock"
      return 0
    fi
  fi
  if ! mv "$stage" "$target" 2>/dev/null; then
    find "$stage" -depth -delete 2>/dev/null || true
    lock_release "$tlock"; lock_release "$lock"
    return 0
  fi
  write_meta "$target" "$ws"
  lock_release "$tlock"
  lock_release "$lock"
  return 0
}

# Promote a cold build to the template slot for this key. The copy is cloned
# and then stripped, so the template never holds path-package units; the live
# target is untouched. The first promoter wins; an existing directory without
# relocation metadata is not a usable template and is replaced.
promote() {
  local target="${1:-}" ws k top root lock tmp tmpl prof any_build
  if in_ci || [ "$(uname -s)" != "Darwin" ]; then return 0; fi
  ws=$(ws_of "${2:-}")
  top=$(repo_top) || return 0
  target="${target:-$(target_dir "$ws")}"
  [ -n "$target" ] || return 0
  k=$(template_key "$ws") || return 0
  root=$(cache_root)
  ensure_root >/dev/null 2>&1 || return 0
  tmpl="$root/t/$k"
  if [ -L "$tmpl" ] || template_usable "$tmpl"; then return 0; fi
  any_build=0
  while IFS= read -r prof; do
    [ -n "$prof" ] || continue
    [ -d "$prof/build" ] && any_build=1
  done <<< "$(profile_roots "$target")"
  [ "$any_build" -eq 1 ] || return 0
  mkdir -p "$root/t" || return 0
  lock="$root/t/.lock.$k"
  lock_acquire "$lock" || return 0
  if [ -L "$tmpl" ]; then lock_release "$lock"; return 0; fi
  if template_usable "$tmpl"; then lock_release "$lock"; return 0; fi
  if [ -e "$tmpl" ]; then
    find "$tmpl" -depth -delete 2>/dev/null || true
    if [ -e "$tmpl" ] || [ -L "$tmpl" ]; then lock_release "$lock"; return 0; fi
  fi
  tmp="$root/t/.tmp.$k.$$"
  find "$tmp" -depth -delete 2>/dev/null || true
  if ! /bin/cp -cRp "$target" "$tmp"; then
    find "$tmp" -depth -delete 2>/dev/null
    lock_release "$lock"
    return 0
  fi
  if ! clean_strip "$tmp" "$top"; then
    find "$tmp" -depth -delete 2>/dev/null
    lock_release "$lock"
    return 0
  fi
  if ! record_template_paths "$tmp" "$(abs_target "$target")"; then
    find "$tmp" -depth -delete 2>/dev/null
    lock_release "$lock"
    return 0
  fi
  if mv "$tmp" "$tmpl" 2>/dev/null; then
    printf '[cache] template promoted for key %s (%s)\n' "$k" "$ws" >&2
  else
    find "$tmp" -depth -delete 2>/dev/null || true
  fi
  lock_release "$lock"
  return 0
}

shell_env() {
  if in_ci || [ "$(uname -s)" != "Darwin" ]; then return 0; fi
  local ws root td
  ws=$(ws_of "${1:-}")
  root=$(cache_root)
  ensure_root >/dev/null 2>&1 || return 0
  [ -w "$root" ] || return 0
  td=$(target_dir "$ws") || return 0
  [ -n "$td" ] || return 0
  seed "$td" "$ws"
  printf 'export FORGE_CHECK_CACHE_WS=%q\n' "$ws"
  printf 'export CARGO_TARGET_DIR=%q\n' "$td"
  printf 'export RUSTFLAGS=%q\n' "$RUSTFLAGS"
}

gc() {
  local dry="${1:-}" root w meta worktree cur_root cur_shell cur t referenced sz total max_gb n nm_keep d nm_root parent_canon
  root=$(cache_root)
  if [ ! -e "$root" ] && [ ! -L "$root" ]; then echo "[cache] nothing to reclaim ($root absent)"; return 0; fi
  if ! ensure_root >/dev/null 2>&1; then
    echo "[cache] nothing to reclaim ($root unsafe)"
    return 0
  fi
  # Dead worktree targets: leaves first (w/<hash>/shell), then w/<hash>.
  for w in "$root"/w/*/* "$root"/w/*; do
    [ -d "$w" ] || continue
    meta="$w/meta"
    [ -f "$meta" ] || continue
    worktree=$(sed -n 's/^worktree=//p' "$meta" | head -1)
    [ -n "$worktree" ] || continue
    [ -d "$worktree" ] && continue
    sz=$(du -sk "$w/target" 2>/dev/null | awk '{print $1}')
    if [ "$dry" = "--dry-run" ]; then
      printf '[gc] would remove dead worktree target %s (%s KB) for %s\n' "$w" "${sz:-0}" "$worktree"
    else
      find "$w" -depth -delete 2>/dev/null && printf '[gc] removed dead worktree target %s (%s KB)\n' "$w" "${sz:-0}"
    fi
  done
  find "$root/results" -name '*.ok' -type f -mtime +14 2>/dev/null | while IFS= read -r f; do
    if [ "$dry" = "--dry-run" ]; then
      echo "[gc] would remove expired result $f"
    else
      rm -f "$f" && echo "[gc] removed expired result $f"
    fi
  done
  cur_root=$(template_key root 2>/dev/null || true)
  cur_shell=$(template_key shell 2>/dev/null || true)
  for t in "$root"/t/*; do
    [ -d "$t" ] || continue
    [ -L "$t" ] && continue
    case "$(basename "$t")" in .tmp.*|.lock.*) continue ;; esac
    if [ -e "$root/t/.lock.$(basename "$t")" ] || [ -L "$root/t/.lock.$(basename "$t")" ]; then
      continue
    fi
    [ "$(basename "$t")" = "$cur_root" ] && continue
    [ "$(basename "$t")" = "$cur_shell" ] && continue
    referenced=0
    for w in "$root"/w/* "$root"/w/*/*; do
      [ -L "$w/target/.forge-seed-key" ] && continue
      [ -f "$w/target/.forge-seed-key" ] || continue
      if [ "$(cut -d'|' -f1 "$w/target/.forge-seed-key")" = "$(basename "$t")" ]; then referenced=1; break; fi
    done
    [ "$referenced" -eq 1 ] && continue
    sz=$(du -sk "$t" 2>/dev/null | awk '{print $1}')
    if [ "$dry" = "--dry-run" ]; then
      printf '[gc] would remove unreferenced template %s (%s KB; current keys %s %s)\n' "$t" "${sz:-0}" "$cur_root" "$cur_shell"
    else
      find "$t" -depth -delete 2>/dev/null && printf '[gc] removed unreferenced template %s (%s KB)\n' "$t" "${sz:-0}" || true
    fi
  done
  # Stale staging dirs from a promote that was killed mid-clone.
  for d in "$root"/t/.tmp.* "$root"/nm/.tmp.*; do
    [ -d "$d" ] || continue
    [ -n "$(find "$d" -prune -mtime +1 -print 2>/dev/null)" ] || continue
    if [ "$dry" = "--dry-run" ]; then
      echo "[gc] would remove stale staging dir $d"
    else
      find "$d" -depth -delete 2>/dev/null && echo "[gc] removed stale staging dir $d"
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
        parent_canon=$(cd "$(dirname "$n")" 2>/dev/null && pwd -P) || continue
        case "$parent_canon/$(basename "$n")" in
          "$nm_root"/*) ;;
          *) continue ;;
        esac
        sz=$(du -sk "$n" 2>/dev/null | awk '{print $1}')
        if [ "$dry" = "--dry-run" ]; then
          printf '[gc] would remove unreferenced node_modules template %s (%s KB)\n' "$n" "${sz:-0}"
        else
          find "$n" -depth -delete 2>/dev/null && printf '[gc] removed unreferenced node_modules template %s (%s KB)\n' "$n" "${sz:-0}" || true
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
      for t in "$root"/t/*; do
        [ -d "$t" ] || continue
        [ -L "$t" ] && continue
        n=$(basename "$t")
        [ "$n" = "$cur_root" ] || [ "$n" = "$cur_shell" ] || continue
        sz=$(du -sk "$t" 2>/dev/null | awk '{print $1}')
        printf '[cache] held by current-key template %s (%s KB)\n' "$t" "${sz:-0}"
      done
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
  seed) seed "${1:-}" "${2:-}" ;;
  promote) promote "${1:-}" "${2:-}" ;;
  fingerprint) fingerprint "$@" ;;
  gc) gc "${1:-}" ;;
  status) status ;;
  clean-strip) clean_strip "${1:-}" "${2:-}" ;;
  *) echo "usage: check_cache.sh {root|ensure-root|key|target-dir|shell-env|seed|promote|fingerprint|gc|status}" >&2; exit 2 ;;
esac
