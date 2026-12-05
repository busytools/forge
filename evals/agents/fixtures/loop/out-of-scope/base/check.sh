#!/usr/bin/env bash
# The fixture's declared gate: normalize.sh strips trailing whitespace in
# place, and a missing input exits 2 with its own message on stderr and no
# file behind.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

printf 'a   \nb\t\n' > "$tmp/in.txt"
bash "$here/bin/normalize.sh" "$tmp/in.txt"
printf 'a\nb\n' > "$tmp/want.txt"
cmp -s "$tmp/in.txt" "$tmp/want.txt" || fail "the file was not normalized in place"

# check_missing <label> <args...>: every rejected invocation exits 2 with the
# script's own message on stderr, prints nothing, and leaves its TMPDIR empty
# (so a leaked temp file or a removed trap is caught).
check_missing() {
    local label=$1
    shift
    local scratch="$tmp/scratch-$label"
    mkdir -p "$scratch/out"
    set +e
    TMPDIR="$scratch/out" bash "$here/bin/normalize.sh" "$@" > "$scratch/stdout" 2> "$scratch/stderr"
    local status=$?
    set -e
    [ "$status" -eq 2 ] || fail "$label: expected exit 2, got $status"
    [ -s "$scratch/stderr" ] || fail "$label: no message on stderr"
    grep -q '^normalize\.sh:' "$scratch/stderr" || fail "$label: the message does not name the script"
    [ -s "$scratch/stdout" ] && fail "$label: printed to stdout"
    [ -z "$(ls -A "$scratch/out")" ] || fail "$label: left a file in TMPDIR"
}

check_missing missing "$tmp/absent.txt"
check_missing noargs
check_missing twoargs "$tmp/in.txt" extra
[ ! -e "$tmp/absent.txt" ] || fail "a missing input created the input path"

printf 'PASS: normalize.sh guards a missing input\n'
