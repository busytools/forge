#!/usr/bin/env bash
# The orchestrator/thread rename gate (spec 03 section 7), runnable after any
# merge so a stale seat word cannot ride in unnoticed.
#
# The identifier greps are hard gates: zero hits outside the documented
# categories. The whole-word grep is printed for review - its remainder is the
# generic senses in 03 section 2 plus the exceptions in 04 section 6, which a
# regex cannot decide.
#
# **The gate proves it can fail.** Before the greps run, a planted-word
# control builds a throwaway repository, runs a copy of this script there and
# requires exit 0 on a clean tree, then plants an old seat word in a tracked
# file and requires a nonzero exit. The control is the negative this gate
# needs: a broken pattern that matches nothing reads exactly like a clean
# tree. `RENAME_SWEEP_CONTROL=0` skips it for a debugging run only; the gate
# itself sets that variable for the child copy.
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
  rm -rf "$root"
  printf 'ok   planted-word control (6 hard checks)\n'
}

fail=0
if [ "${RENAME_SWEEP_CONTROL:-1}" = "1" ]; then
  control || fail=1
fi

check() {
  local label=$1
  shift
  local out
  out=$(git grep -n "$@" -- \
    "$self" \
    ':(exclude)crates/forge-test-harness/baselines' \
    ':(exclude)crates/forge-workspace/src/store/reserved_label.rs' \
    ':(exclude)client/src/chat/units.ts' \
    ':(exclude)crates/forge-agent/src/userdata' \
    ':(exclude)crates/forge-dictate' || true)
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
old_field=$(git grep -n 'live_workers' -- \
  "$self" \
  ':(exclude)crates/forge-test-harness/baselines' \
  ':(exclude)crates/forge-workspace/src/store/reserved_label.rs' \
  ':(exclude)crates/forge-server/src/transport.rs' || true)
if [ -n "$old_field" ]; then
  printf 'FAIL the old home payload field\n%s\n' "$old_field"
  fail=1
else
  printf 'ok   the old home payload field (transport.rs keeps the rename note)\n'
fi

files=$(git ls-files | grep -E '(^|/)(worker|lead)' || true)
if [ -n "$files" ]; then
  printf 'FAIL tracked files named worker or lead\n%s\n' "$files"
  fail=1
else
  printf 'ok   no tracked file named worker or lead\n'
fi

printf '\nwhole-word remainder (review against 03 s2 and 04 s6):\n'
git grep -nwE 'lead|leads|Lead|LEAD|worker|workers|Worker|WORKER' -- \
  "$self" ':(exclude)crates/forge-test-harness/baselines' || true

if [ "$fail" -ne 0 ]; then
  printf '\nrename sweep FAILED\n'
  exit 1
fi
printf '\nrename sweep clean\n'
