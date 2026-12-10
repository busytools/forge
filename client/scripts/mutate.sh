#!/bin/sh
# Stryker with npm's appended arguments, cleaning the vitest tmp dir whatever
# ends the run, exit status or a signal.
#
# npm appends `run` arguments to the END of the script line, so the old inline
# `stryker run; ...; exit $rc` turned `-- --mutate <file>` into arguments to
# `exit`: Stryker mutated the whole configured set and the run then died with
# "exit: too many arguments". A script of its own receives them as positional
# parameters, so `--mutate <file>` reaches Stryker.
#
# The cleanup is a trap rather than a trailing `rm`: a signal that kills the
# shell before the last line leaves the tmp dir behind, and CTRL-C on a
# campaign is the ordinary way a run ends.
set -u
cleanup() {
    rm -rf node_modules/.vitest-tmp
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP
TMPDIR="$PWD/node_modules/.vitest-tmp"
export TMPDIR
./node_modules/.bin/stryker run "$@"
rc=$?
exit $rc
