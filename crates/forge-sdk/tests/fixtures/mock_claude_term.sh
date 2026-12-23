#!/usr/bin/env bash
# Mock: ignores stdin EOF and exits 143 on SIGTERM, the graceful close the
# reference `claude` CLI gives. Drives close_sigterms_an_eof_ignoring_child
# in crates/forge-sdk/tests/transport_process.rs: the child resolves clean
# inside the 5 s close budget (CLOSE_WAIT_TIMEOUT) without the child-SIGKILL
# fallback, while its TERM-ignoring descendant is ended by the post-wait
# process-group SIGKILL.
set -euo pipefail
# A non-interactive shell cannot trap a signal ignored on entry (nohup,
# a TERM-ignoring runner), so re-exec once through python3 with SIGTERM
# and SIGHUP reset to their defaults.
if [ "${FORGE_TEST_SIGNALS_RESET:-}" != "1" ]; then
    export FORGE_TEST_SIGNALS_RESET=1
    exec python3 -c 'import os, signal, sys; signal.signal(signal.SIGTERM, signal.SIG_DFL); signal.signal(signal.SIGHUP, signal.SIG_DFL); os.execvp(sys.argv[1], sys.argv[1:])' "$0" "$@"
fi
: "${FORGE_TEST_ORPHAN_MARKER:?the test must name its pid marker}"
trap 'exit 143' TERM
# Its descendant ignores TERM, so only the post-wait process-group
# SIGKILL ends it - the cleanup the SIGTERM-exit path must still do.
( trap '' TERM; exec sleep 300 ) </dev/null >/dev/null 2>&1 &
printf '%s\n' "$!" > "$FORGE_TEST_ORPHAN_MARKER"

while :; do
    sleep 0.05
done
