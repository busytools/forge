#!/usr/bin/env bash
# The orchestrator/thread rename gate (spec 03 section 7), runnable after any
# merge so a stale seat word cannot ride in unnoticed.
#
# The identifier greps are hard gates: zero hits outside the documented
# categories. The whole-word grep is printed for review - its remainder is the
# generic senses in 03 section 2 plus the exceptions in 04 section 6, which a
# regex cannot decide.
#
# Exclusions encoded here, each an 04 section 6 row:
# - the recorded old-version captures under crates/forge-test-harness/baselines
# - the migration code that must name the old forms to rewrite them
# - the client's spawn-failure parser, which reads the old prefix on purpose
# - the pre-cut tag reads in forge-agent (old transcripts as old data)
# - forge-dictate's own speech-engine worker, a generic sense (03 section 2)
set -euo pipefail
cd "$(dirname "$0")/.."

fail=0
check() {
  local label=$1
  shift
  local out
  out=$(git grep -n "$@" -- \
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
  'worker_status_changed|worker_spawn_failed_notice|close_worker|spawn_worker|despawn_worker'
check 'the old wait and evidence keys' \
  'lead_verified|lead_verification|kind: "lead"|WaitingKind::Lead'
old_field=$(git grep -n 'live_workers' -- \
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
  ':(exclude)crates/forge-test-harness/baselines' | wc -l

if [ "$fail" -ne 0 ]; then
  printf '\nrename sweep FAILED\n'
  exit 1
fi
printf '\nrename sweep clean\n'
