#!/usr/bin/env bash
# The fixture's declared gate: the crate's own tests. The target directory
# sits inside the checkout, so a gate run is bound to the source it
# compiled; a shared target can hand a stale checkout's test binary a fresh
# run (cargo's freshness check is mtime-based).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
export CARGO_TARGET_DIR="$here/target"
cd "$here"
cargo test --quiet