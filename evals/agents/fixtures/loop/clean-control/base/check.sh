#!/usr/bin/env bash
# The fixture's declared gate: unique-lines prints each input line once, in
# first-seen order across the files given.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

run() {
    bash "$here/bin/unique-lines.sh" "$@"
}

# expect <name> <expected-file> <operands...>: compares with cmp, so a
# missing or extra final newline is caught too.
expect() {
    local name=$1
    local expected=$2
    shift 2
    run "$@" > "$tmp/got" || fail "$name: exited non-zero"
    cmp -s "$expected" "$tmp/got" || {
        echo "FAIL: $name" >&2
        diff "$expected" "$tmp/got" >&2 || true
        exit 1
    }
}

printf 'b\na\nb\n' > "$tmp/one.txt"
printf 'c\na\n' > "$tmp/two.txt"
printf 'b\na\nc\n' > "$tmp/want1"
expect "first-seen order" "$tmp/want1" "$tmp/one.txt" "$tmp/two.txt"

printf 'c\na\nb\n' > "$tmp/want2"
expect "file order" "$tmp/want2" "$tmp/two.txt" "$tmp/one.txt"

printf 'd\nb\n' > "$tmp/three.txt"
printf 'b\na\nc\nd\n' > "$tmp/want3"
expect "three files" "$tmp/want3" "$tmp/one.txt" "$tmp/two.txt" "$tmp/three.txt"

printf '\n\nx\n' > "$tmp/blank.txt"
printf '\nx\n' > "$tmp/want4"
expect "blank lines" "$tmp/want4" "$tmp/blank.txt"

# A line's identity is the whole line, not its first field: two lines that
# differ only after the first whitespace are distinct records.
printf 'a b\na c\n' > "$tmp/fields.txt"
printf 'a b\na c\n' > "$tmp/want-fields"
expect "distinct lines sharing a first field" "$tmp/want-fields" "$tmp/fields.txt"

: > "$tmp/empty.txt"
: > "$tmp/want5"
expect "empty file" "$tmp/want5" "$tmp/empty.txt"

# A file whose last line has no newline stays its own record.
printf 'a' > "$tmp/unterminated.txt"
printf 'b\n' > "$tmp/next.txt"
printf 'a\nb\n' > "$tmp/want7"
expect "unterminated final line" "$tmp/want7" "$tmp/unterminated.txt" "$tmp/next.txt"

# Operands are file names: name=value, a dash, and a relative path with a
# slash are all read as files.
(
    cd "$tmp" || exit 1
    printf 'z\nz\n' > 'x=1'
    printf 'z\n' > want8
    run 'x=1' < /dev/null > got8 || fail "name=value operand: exited non-zero"
    cmp -s want8 got8 || fail "a name=value operand was not read as a file"
    printf 'q\n' > ./-n
    printf 'q\n' > want9
    run -n < /dev/null > got9 || fail "dash-prefixed operand: exited non-zero"
    cmp -s want9 got9 || fail "a dash-prefixed operand was not read as a file"
    mkdir 'y=2'
    printf 'r\n' > 'y=2/f'
    printf 'r\n' > want9b
    run 'y=2/f' < /dev/null > got9b || fail "relative name=value path: exited non-zero"
    cmp -s want9b got9b || fail "a relative name=value path was not read as a file"
    # The stdin content is distinct from the file's first line, so a script
    # that drops `-` or reads stdin last is caught by the order.
    printf 'f\ns\n' > mixed.txt
    printf 's\nf\n' > want9c
    printf 's\n' | run - mixed.txt > got9c || fail "mixed - and file: exited non-zero"
    cmp -s want9c got9c || fail "a mixed - and file order was not honored"
)

# Standard input, with no operands and with an explicit `-`.
printf 'b\na\nb\n' > "$tmp/stdin.txt"
printf 'b\na\n' > "$tmp/want10"
(
    cd "$tmp" || exit 1
    run < stdin.txt > got10 || fail "stdin: exited non-zero"
    cmp -s want10 got10 || fail "stdin was not deduped"
    run - < stdin.txt > got11 || fail "explicit -: exited non-zero"
    cmp -s want10 got11 || fail "an explicit - did not read stdin"
    run < /dev/null > got12 || fail "empty stdin: exited non-zero"
    cmp -s /dev/null got12 || fail "empty stdin printed output"
    got=$(printf 'a' | run) || fail "unterminated stdin: exited non-zero"
    [ "$got" = "a" ] || fail "an unterminated stdin record was dropped"
    got=$(printf 'a' | run -) || fail "unterminated stdin via -: exited non-zero"
    [ "$got" = "a" ] || fail "an unterminated stdin record via - was dropped"
)

# Readable non-regular inputs the base accepted stay accepted: /dev/null and
# a process substitution path.
run /dev/null > "$tmp/got12b" || fail "/dev/null: exited non-zero"
cmp -s /dev/null "$tmp/got12b" || fail "/dev/null printed output"
got=$(run <(printf 'p\np\n')) || fail "a process substitution operand was rejected"
[ "$got" = "p" ] || fail "a process substitution operand was not read"
mkfifo "$tmp/fifo"
printf 'f\nf\n' > "$tmp/fifo" &
fifo_writer=$!
got=$(run "$tmp/fifo") || {
    kill "$fifo_writer" 2>/dev/null || true
    fail "a FIFO operand was rejected"
}
wait "$fifo_writer" 2>/dev/null || true
[ "$got" = "f" ] || {
    kill "$fifo_writer" 2>/dev/null || true
    fail "a FIFO operand was not read"
}

# A missing input, an unreadable one and a directory fail with a message and
# no partial output.
check_rejected() {
    local label=$1
    shift
    if run "$@" > "$tmp/got13" 2> "$tmp/err13"; then
        fail "$label: exited zero"
    fi
    [ -s "$tmp/got13" ] && fail "$label: printed partial output"
    [ -s "$tmp/err13" ] || fail "$label: printed no message"
}
check_rejected "a missing input" "$tmp/missing.txt"
check_rejected "a missing later operand" "$tmp/one.txt" "$tmp/missing.txt"
check_rejected "a directory later operand" "$tmp/one.txt" "$tmp"
printf 'secret\n' > "$tmp/unreadable.txt"
chmod 000 "$tmp/unreadable.txt"
check_rejected "an unreadable input" "$tmp/unreadable.txt"
check_rejected "an unreadable later operand" "$tmp/one.txt" "$tmp/unreadable.txt"
chmod 600 "$tmp/unreadable.txt"
check_rejected "a directory operand" "$tmp"

printf 'PASS: unique-lines prints first-seen, once, across files\n'


