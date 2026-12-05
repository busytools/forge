#!/usr/bin/env bash
# Print each file's lines once, sorted.
set -euo pipefail
sort -u "$@"
