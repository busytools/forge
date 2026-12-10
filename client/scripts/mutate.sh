#!/bin/sh
# Stryker with npm's appended arguments, cleaning the vitest tmp dir whatever
# the run's exit.
#
# npm appends `run` arguments to the END of the script line, so the old inline
# `stryker run; ...; exit $rc` turned `-- --mutate <file>` into arguments to
# `exit`: Stryker mutated the whole configured set and the run then died with
# "exit: too many arguments". A script of its own receives them as positional
# parameters, so `--mutate <file>` reaches Stryker.
set -u
TMPDIR="$PWD/node_modules/.vitest-tmp"
export TMPDIR
./node_modules/.bin/stryker run "$@"
rc=$?
rm -rf node_modules/.vitest-tmp
exit $rc
