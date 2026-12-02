#!/usr/bin/env bash
# Print the TeamIdentifier a bundle's signature carries, and fail when the
# bundle is ad-hoc signed.
#
# Usage: browser_host_signature.sh <bundle>
#
# Env overrides:
#   CODESIGN   the codesign binary (default: codesign on PATH)
#
# **A TCC grant is keyed to the code requirement.** An ad-hoc bundle's
# requirement is its CDHash, which changes on every rebuild, so an install must
# not treat one as a signed host: this exits non-zero for `Signature=adhoc`
# and for a missing or `not set` TeamIdentifier.
set -euo pipefail

CODESIGN="${CODESIGN:-codesign}"
bundle="${1:?usage: browser_host_signature.sh <bundle>}"

if ! output=$("$CODESIGN" -dv --verbose=4 "$bundle" 2>&1); then
    echo "[ERROR] codesign could not read the signature of $bundle" >&2
    exit 3
fi

# codesign prints the detail on stderr; the caller has both streams here.
team=$(printf '%s\n' "$output" | sed -n 's/^TeamIdentifier=//p' | head -1)
case "$team" in
    "")
        echo "[ERROR] $bundle's signature carries no TeamIdentifier line" >&2
        exit 3
        ;;
    "not set")
        echo "[ERROR] $bundle is ad-hoc signed (TeamIdentifier not set)" >&2
        exit 3
        ;;
esac
printf '%s\n' "$team"
