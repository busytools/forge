#!/usr/bin/env bash
# Normalize a text file in place: strip trailing whitespace from every line.
set -euo pipefail
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT INT TERM
mode=$(stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1")
sed -e 's/[[:space:]]*$//' -- "$1" > "$tmp"
chmod "$mode" "$tmp"
mv "$tmp" "$1"
