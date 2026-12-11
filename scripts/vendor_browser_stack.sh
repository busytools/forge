#!/usr/bin/env bash
# scripts/vendor_browser_stack.sh - fetch, verify and unpack the driver
# stack the server runs: node and @playwright/mcp, beside the browser host
# forge ships. This is the driver, not the engine: the engine is the CEF
# host bundle `scripts/stage-browser-host.sh` builds, and a client carries
# neither (the browser belongs to the server now).
#
# Idempotent at the pins below: anything already there at its pinned version
# is left alone. `scripts/install.sh` runs this after staging the host, and
# the pins are printed either way so an install log names the stack it put
# down.
#
# Where each hash comes from, because they are not all the same kind:
#
#   node    - nodejs.org publishes SHASUMS256.txt per release; the value
#             below is that file's line for the pinned platform's tarball.
#   mcp     - npm verifies every tarball against the registry's own
#             integrity, so the pin is the version itself.
#             `--ignore-scripts` keeps playwright's installer from fetching
#             a browser the host does not use.
#
# Env overrides:
#   FORGE_BROWSER_STACK_DIR   where the stack lands (default: forge's
#                             app-support browser root, which is where the
#                             server reads it)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

NODE_VERSION="v24.21.0"
NODE_SHA256="bed7eea5325e1108f32ce5228ddd6a5f0f08a499ee42aa7442aea583702f6057"
PLAYWRIGHT_MCP_VERSION="0.0.83"

case "$(uname -s)-$(uname -m)" in
    Darwin-arm64)
        NODE_ARCH="darwin-arm64"
        ;;
    Darwin-x86_64)
        echo "[ERROR] only Apple Silicon is vendored so far: the x64 artifacts carry their" >&2
        echo "        own hashes, and nothing here has measured or pinned them." >&2
        exit 1
        ;;
    *)
        echo "[ERROR] the driver stack is vendored for macOS only: this is $(uname -s)-$(uname -m)." >&2
        echo "        Windows is parked (issue #1774)." >&2
        exit 1
        ;;
esac

need() {
    command -v "$1" >/dev/null 2>&1 || {
        echo "[ERROR] $1 is required and not on PATH" >&2
        exit 1
    }
}
need curl
need shasum
need npm
need tar

STACK="${FORGE_BROWSER_STACK_DIR:-$HOME/Library/Application Support/forge/browser/stack}"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/forge-browser-stack.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# Fail on bytes that are not the pinned ones. A partial download and a
# tampered one look the same here, and both must not reach the install.
verify_sha256() {
    local file="$1" want="$2" what="$3"
    local got
    got="$(shasum -a 256 "$file" | awk '{print $1}')"
    if [ "$got" != "$want" ]; then
        echo "[ERROR] $what does not hash to its pin:" >&2
        echo "        want $want" >&2
        echo "        got  $got" >&2
        exit 1
    fi
}

fetch() {
    local url="$1" out="$2"
    echo "[..] fetching $url"
    curl -fSL --retry 3 -o "$out" "$url"
}

# --- node: bin/node alone -------------------------------------------------

node_bin="$STACK/node/bin/node"
if [ -x "$node_bin" ] && [ "$("$node_bin" --version 2>/dev/null || true)" = "$NODE_VERSION" ]; then
    echo "[..] node $NODE_VERSION is already vendored"
else
    tarball="node-$NODE_VERSION-$NODE_ARCH.tar.gz"
    fetch "https://nodejs.org/dist/$NODE_VERSION/$tarball" "$WORK/$tarball"
    verify_sha256 "$WORK/$tarball" "$NODE_SHA256" "node $NODE_VERSION"
    # `bin/node` alone: the rest of the tree is npm and headers, which
    # nothing here needs.
    tar -xzf "$WORK/$tarball" -C "$WORK" "node-$NODE_VERSION-$NODE_ARCH/bin/node"
    mkdir -p "$STACK/node/bin"
    install -m 755 "$WORK/node-$NODE_VERSION-$NODE_ARCH/bin/node" "$node_bin"
fi

# --- @playwright/mcp: the driver, with no browser of its own --------------

mcp_dir="$STACK/playwright-mcp"
mcp_manifest="$mcp_dir/node_modules/@playwright/mcp/package.json"
if [ -f "$mcp_manifest" ] && [ "$(node -p "require('$mcp_manifest').version" 2>/dev/null || true)" = "$PLAYWRIGHT_MCP_VERSION" ]; then
    echo "[..] @playwright/mcp $PLAYWRIGHT_MCP_VERSION is already vendored"
else
    mkdir -p "$mcp_dir"
    printf '{\n  "private": true,\n  "dependencies": { "@playwright/mcp": "%s" }\n}\n' \
        "$PLAYWRIGHT_MCP_VERSION" > "$mcp_dir/package.json"
    echo "[..] installing @playwright/mcp $PLAYWRIGHT_MCP_VERSION"
    npm install --prefix "$mcp_dir" --no-audit --no-fund --ignore-scripts --silent
    got="$(node -p "require('$mcp_manifest').version")"
    if [ "$got" != "$PLAYWRIGHT_MCP_VERSION" ]; then
        echo "[ERROR] @playwright/mcp installed as $got, expected $PLAYWRIGHT_MCP_VERSION" >&2
        exit 1
    fi
fi

# --- the driver patches: applied on every run -----------------------------
#
# Every patch is pinned to the @playwright/mcp bundle's own excerpt: the file
# chooser surface (Playwright intercepts it, so the host asks the person or
# answers the agent through the MCP's own upload tool), the per-page target id
# the service keys on and the listing that reads it from memory, selection by
# that target, a listing that reads instead of creating, and **the per-slot
# target scope**: a slot's driver attaches to the one page FORGE_BROWSER_TARGET
# names and detaches every other target before it can become a page, which is
# what keeps a cross-site popup from muting the driver (row 0b2fdf19). They
# are reapplied here so a stack vendored before a patch is brought up to it,
# and the patch fails loudly when a version bump changes a pinned needle.
# **A bump of PLAYWRIGHT_MCP_VERSION must move every pinned excerpt beside
# this script and keep the slot-target guard**; the checkers below are what
# make a dropped patch fail the install rather than ship silently.
node "$SCRIPT_DIR/patch_browser_stack.mjs" "$STACK"

# **The patched listing is checked by running it, not by reading it**: a
# re-vendor or an @playwright/mcp bump that restores upstream's page-creating
# `ensureTab` arm fails here, before any driver can leak a renderer per tick
# (#2581).
node "$SCRIPT_DIR/check_browser_stack_list.mjs" "$STACK"

# **A listing must not wait on a renderer.** Run against stub tabs - one whose
# CDP attach never settles - so a bundle that reads the target id per listing
# fails here rather than holding every session's calls behind one paused page
# (#2732).
node "$SCRIPT_DIR/check_browser_stack_tabs.mjs" "$STACK"

# **A slot's driver must attach to one page.** The guard is sliced out of the
# patched bundle and run against stub targets: a foreign target is detached
# before any page object exists, the driver's own target and an unset variable
# fall through. A bundle with no guard - every stack before this cut - fails
# here (row 0b2fdf19).
node "$SCRIPT_DIR/check_browser_stack_slot.mjs" "$STACK"

# **The patch count is the patcher's own list**, never a number kept in step
# by hand: a patch added there is applied and recorded together.
patch_count="$(node "$SCRIPT_DIR/patch_browser_stack.mjs" --print-patch-count)"
printf 'node %s %s\n@playwright/mcp %s (npm integrity)\nforge-driver-patches %s\n' \
    "$NODE_VERSION" "$NODE_SHA256" "$PLAYWRIGHT_MCP_VERSION" "$patch_count" \
    > "$STACK/manifest.txt"

node_size="$(du -sh "$STACK/node" 2>/dev/null | awk '{print $1}')"
mcp_size="$(du -sh "$STACK/playwright-mcp" 2>/dev/null | awk '{print $1}')"

echo "[OK] driver stack at $STACK"
echo "     node $NODE_VERSION ($node_size)"
echo "     @playwright/mcp $PLAYWRIGHT_MCP_VERSION ($mcp_size)"
