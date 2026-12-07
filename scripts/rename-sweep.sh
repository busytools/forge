#!/usr/bin/env bash
# The orchestrator/thread rename gate (spec 03 section 7), runnable after any
# merge so a stale seat word cannot ride in unnoticed.
#
# The identifier greps are hard gates: zero hits outside the documented
# categories. The whole-word grep is printed for review - its remainder is the
# generic senses in 03 section 2 plus the exceptions in 04 section 6, which a
# regex cannot decide.
#
# **The gate proves it can fail.** Before the greps run, a control builds a
# throwaway repository and runs a copy of this script there. It requires exit
# 0 on a clean tree; then plants one old word per hard check in a tracked
# file, requiring a nonzero exit that NAMES the check the plant exists for;
# then forces a git grep error through a PATH shim and requires the named
# broken-reader failure; then runs a copy outside any work tree and requires
# the refusal. The control is the negative this gate needs: a broken pattern
# that matches nothing, a swallowed reader error and a missing work tree all
# read exactly like a clean tree. `RENAME_SWEEP_CONTROL=0` skips it for a
# debugging run only; the gate itself sets that variable for the child copy.
#
# Exclusions encoded here, each an 04 section 6 row:
# - the script itself, whose own patterns and prose name the old words
# - the recorded old-version captures under crates/forge-test-harness/baselines
# - the migration code that must name the old forms to rewrite them
# - the client's spawn-failure parser, which reads the old prefix on purpose
# - the pre-cut tag reads in forge-agent (old transcripts as old data)
# - forge-dictate's own speech-engine worker, a generic sense (03 section 2)
set -euo pipefail
cd "$(dirname "$0")/.."

# **Fail closed.** Every check below reads `git grep`; outside a work tree,
# or with git broken, those answer "no match" for a tree they never read,
# which reads exactly like a clean scan. A gate that cannot read the tree is
# a failure, not a pass.
if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  printf 'FAIL the sweep must run inside a git work tree; refusing to report a clean scan\n'
  exit 1
fi

self=':(exclude)scripts/rename-sweep.sh'

control() {
  local root out
  root=$(mktemp -d "${TMPDIR:-/tmp}/rename-sweep-control.XXXXXX")
  mkdir -p "$root/scripts"
  cp "$0" "$root/scripts/rename-sweep.sh"
  git -C "$root" init -q
  printf 'fn clean() {}\n' >"$root/clean.rs"
  git -C "$root" add -A
  if ! out=$(RENAME_SWEEP_CONTROL=0 "$root/scripts/rename-sweep.sh" 2>&1); then
    printf 'FAIL planted-word control: the gate failed a clean tree\n%s\n' "$out"
    rm -rf "$root"
    return 1
  fi
  # One plant per hard check, and each plant must be NAMED by the check it
  # exists for: a plant the gate catches by accident proves nothing about
  # the check that lost its pattern. `label|text|file`.
  local plant
  while IFS='|' read -r label text plant; do
    [ -z "$label" ] && continue
    printf '%s\n' "$text" >"$root/$plant"
    git -C "$root" add -A
    if out=$(RENAME_SWEEP_CONTROL=0 "$root/scripts/rename-sweep.sh" 2>&1); then
      printf 'FAIL planted-word control: %s planted but the gate passed\n%s\n' "$label" "$out"
      rm -rf "$root"
      return 1
    fi
    if ! printf '%s\n' "$out" | grep -qxF "FAIL $label"; then
      printf 'FAIL planted-word control: %s planted but the gate did not name it\n%s\n' \
        "$label" "$out"
      rm -rf "$root"
      return 1
    fi
    git -C "$root" rm -q --cached "$plant"
    rm -f "$root/$plant"
  done <<'PLANTS'
SessionKind and the reserved label|fn planted() { let _ = SessionKind::Lead; }|planted.rs
the Worker* type family|fn planted() { let _ = WorkerStatus::Running; }|family.rs
the old snake_case wire keys|{"close_worker": true}|wire_keys.json
the old wait and evidence keys|{"lead_verified": "ok"}|wait_keys.json
the old home payload field|{"live_workers": 3}|home_field.json
tracked files named worker or lead||worker-probe.txt
PLANTS
  # A reader that errors must fail the gate BY NAME. The shim passes
  # `rev-parse` through and answers every `grep` with exit 2 - the pre-fix
  # `|| true` swallowed exactly this and read clean.
  local real_git shim
  real_git=$(command -v git)
  shim="$root/shim"
  mkdir -p "$shim"
  printf '#!/usr/bin/env bash\nif [ "$1" = "grep" ]; then exit 2; fi\nexec "%s" "$@"\n' \
    "$real_git" >"$shim/git"
  chmod +x "$shim/git"
  if out=$(PATH="$shim:$PATH" RENAME_SWEEP_CONTROL=0 "$root/scripts/rename-sweep.sh" 2>&1); then
    printf 'FAIL planted-word control: a failing git grep passed the gate\n%s\n' "$out"
    rm -rf "$root"
    return 1
  fi
  if ! printf '%s\n' "$out" | grep -qxF 'FAIL SessionKind and the reserved label (git grep failed)'; then
    printf 'FAIL planted-word control: a failing git grep was not named\n%s\n' "$out"
    rm -rf "$root"
    return 1
  fi
  # And outside any work tree the gate must refuse, not scan nothing.
  local outside
  outside=$(mktemp -d "${TMPDIR:-/tmp}/rename-sweep-outside.XXXXXX")
  mkdir -p "$outside/scripts"
  cp "$0" "$outside/scripts/rename-sweep.sh"
  if out=$(RENAME_SWEEP_CONTROL=0 "$outside/scripts/rename-sweep.sh" 2>&1); then
    printf 'FAIL planted-word control: the sweep passed outside a work tree\n%s\n' "$out"
    rm -rf "$root" "$outside"
    return 1
  fi
  if ! printf '%s\n' "$out" |
    grep -qxF 'FAIL the sweep must run inside a git work tree; refusing to report a clean scan'; then
    printf 'FAIL planted-word control: the outside-tree refusal did not name itself\n%s\n' "$out"
    rm -rf "$root" "$outside"
    return 1
  fi
  rm -rf "$root" "$outside"
  printf 'ok   planted-word control (6 checks, a broken reader, an outside tree)\n'
}

fail=0
if [ "${RENAME_SWEEP_CONTROL:-1}" = "1" ]; then
  control || fail=1
fi

check() {
  local label=$1
  shift
  local out rc=0
  out=$(git grep -n "$@" -- \
    "$self" \
    ':(exclude)crates/forge-test-harness/baselines' \
    ':(exclude)crates/forge-workspace/src/store/reserved_label.rs' \
    ':(exclude)client/src/chat/units.ts' \
    ':(exclude)crates/forge-agent/src/userdata' \
    ':(exclude)crates/forge-dictate') || rc=$?
  # git grep exits 0 on a match, 1 on none and 2 on an error. Only 1 is the
  # clean answer; an error is a check that never read the tree.
  if [ "$rc" -gt 1 ]; then
    printf 'FAIL %s (git grep failed)\n%s\n' "$label" "$out"
    fail=1
    return
  fi
  if [ -n "$out" ]; then
    printf 'FAIL %s\n%s\n' "$label" "$out"
    fail=1
  else
    printf 'ok   %s\n' "$label"
  fi
}

check 'SessionKind and the reserved label' \
  -E 'SessionKind::(Lead|Worker)|LEAD_LABEL|FORGE_WORKER_TAG_PREFIX|worker_tag'
check 'the Worker* type family' \
  -E 'Worker(Status|Entry|Liveness|Tree|Ref|Facade|Capacity|CapSource|Spawn|Despawn|Update|Deliver|Target|Row|Tag)'
check 'the old snake_case wire keys' \
  -E 'worker_status_changed|worker_spawn_failed_notice|close_worker|spawn_worker|despawn_worker'
check 'the old wait and evidence keys' \
  -E 'lead_verified|lead_verification|kind: "lead"|WaitingKind::Lead'
old_field_rc=0
old_field=$(git grep -n 'live_workers' -- \
  "$self" \
  ':(exclude)crates/forge-test-harness/baselines' \
  ':(exclude)crates/forge-workspace/src/store/reserved_label.rs' \
  ':(exclude)crates/forge-server/src/transport.rs') || old_field_rc=$?
if [ "$old_field_rc" -gt 1 ]; then
  printf 'FAIL the old home payload field (git grep failed)\n%s\n' "$old_field"
  fail=1
elif [ -n "$old_field" ]; then
  printf 'FAIL the old home payload field\n%s\n' "$old_field"
  fail=1
else
  printf 'ok   the old home payload field (transport.rs keeps the rename note)\n'
fi

files_rc=0
files=$(git ls-files) || files_rc=$?
if [ "$files_rc" -ne 0 ]; then
  printf 'FAIL the tracked-file check (git ls-files failed)\n'
  fail=1
else
  files=$(printf '%s\n' "$files" | grep -E '(^|/)(worker|lead)' || true)
  if [ -n "$files" ]; then
    printf 'FAIL tracked files named worker or lead\n%s\n' "$files"
    fail=1
  else
    printf 'ok   no tracked file named worker or lead\n'
  fi
fi

printf '\nwhole-word remainder (review against 03 s2 and 04 s6):\n'
remainder_rc=0
remainder=$(git grep -nwE 'lead|leads|Lead|LEAD|worker|workers|Worker|WORKER' -- \
  "$self" ':(exclude)crates/forge-test-harness/baselines') || remainder_rc=$?
if [ "$remainder_rc" -gt 1 ]; then
  printf 'FAIL the whole-word remainder read (git grep failed)\n%s\n' "$remainder"
  fail=1
else
  printf '%s\n' "$remainder"
fi

if [ "$fail" -ne 0 ]; then
  printf '\nrename sweep FAILED\n'
  exit 1
fi
printf '\nrename sweep clean\n'
