#!/usr/bin/env bash
# Stage the server's CEF host as a signed app bundle.
#
# **The server's own bundle, never the client's.** forge-server spawns this
# executable per profile; nothing in it comes from a client install. The
# layout is CEF's own macOS rule - the framework in Contents/Frameworks and
# five helper apps beside it, each re-entering this same executable - so
# Chromium's subprocesses work with no Tauri and no client app anywhere.
#
# Usage: stage-browser-host.sh
#
# Env overrides:
#   FORGE_BROWSER_BIN       the built host executable
#                           (default: <target>/release/forge-browser)
#   CEF_DIR                 the unpacked CEF distribution
#                           (default: discovered under the cargo target dir,
#                           then under CEF_PATH when that is set)
#   CARGO_TARGET_DIR        the cargo target dir to discover CEF under
#   FORGE_BROWSER_HOST_DIR  where the bundle is installed
#                           (default: ~/Library/Application Support/forge/browser-host)
#   FORGE_SIGN_IDENTITY     the codesigning identity (default: APPLE_SIGNING_IDENTITY,
#                           then the first Developer ID Application identity the
#                           machine holds)
#   FORGE_BROWSER_ADHOC=1   sign the host ad-hoc even when an identity is
#                           available (local development only: macOS re-prompts
#                           for TCC access on every rebuild)
set -euo pipefail

if [ "$(uname -s)" != "Darwin" ]; then
    exit 0
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
INSTALL_DIR="${FORGE_BROWSER_HOST_DIR:-$HOME/Library/Application Support/forge/browser-host}"
BIN="${FORGE_BROWSER_BIN:-$TARGET/release/forge-browser}"
CEF_DIR="${CEF_DIR:-$(find "$TARGET" -type d -path '*/out/cef_macos_aarch64' -print -quit 2>/dev/null)}"
# **CI keeps the distribution in its download cache, not under target**:
# cef-dll-sys unpacks under CEF_PATH/<version> when that is set, and a build
# restored from the cache links it there without a copy under target.
if [ -z "$CEF_DIR" ] && [ -n "${CEF_PATH:-}" ]; then
    CEF_DIR="$(find "$CEF_PATH" -type d -name 'cef_macos_aarch64' -print -quit 2>/dev/null)"
fi
VERSION="$(grep -m1 '^version = ' "$ROOT/Cargo.toml" | cut -d'"' -f2)"

# CEF derives every helper's name from the main bundle's executable, so this
# name is the layout, not a label.
MAIN="Forge Browser"
IDENTIFIER="dev.vedhavyas.forge.browser-host"

if [ -z "$CEF_DIR" ] || [ ! -d "$CEF_DIR/Chromium Embedded Framework.framework" ]; then
    echo "[ERROR] the CEF distribution is not unpacked under $TARGET${CEF_PATH:+ or $CEF_PATH} - build forge-browser first" >&2
    exit 1
fi
if [ ! -x "$BIN" ]; then
    echo "[ERROR] no browser host executable at $BIN - build forge-browser first" >&2
    exit 1
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

APP="$STAGE/$MAIN.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks"
cp "$BIN" "$APP/Contents/MacOS/$MAIN"
chmod +x "$APP/Contents/MacOS/$MAIN"
cp -R "$CEF_DIR/Chromium Embedded Framework.framework" "$APP/Contents/Frameworks/"

write_plist() {
    local name="$1" app="$2"
    printf '%s\n' \
        '<?xml version="1.0" encoding="UTF-8"?>' \
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
        '<plist version="1.0">' \
        '<dict>' \
        "	<key>CFBundleName</key>" "	<string>$name</string>" \
        "	<key>CFBundleIdentifier</key>" "	<string>$IDENTIFIER</string>" \
        "	<key>CFBundleDisplayName</key>" "	<string>$name</string>" \
        '	<key>CFBundleDevelopmentRegion</key>' '	<string>English</string>' \
        "	<key>CFBundleVersion</key>" "	<string>$VERSION</string>" \
        "	<key>CFBundleExecutable</key>" "	<string>$name</string>" \
        '	<key>CFBundleInfoDictionaryVersion</key>' '	<string>6.0</string>' \
        '	<key>CFBundlePackageType</key>' '	<string>APPL</string>' \
        '	<key>CFBundleSignature</key>' '	<string>????</string>' \
        "	<key>CFBundleShortVersionString</key>" "	<string>$VERSION</string>" \
        '	<key>LSFileQuarantineEnabled</key>' '	<true/>' \
        '	<key>LSMinimumSystemVersion</key>' '	<string>11.0</string>' \
        '	<key>LSUIElement</key>' '	<string>1</string>' \
        '	<key>NSSupportsAutomaticGraphicsSwitching</key>' '	<true/>' \
        '</dict>' \
        '</plist>' > "$app/Contents/Info.plist"
}

write_plist "$MAIN" "$APP"

for SUFFIX in "Helper (GPU)" "Helper (Renderer)" "Helper (Plugin)" "Helper (Alerts)" "Helper"; do
    NAME="$MAIN $SUFFIX"
    HELPER="$APP/Contents/Frameworks/$NAME.app"
    mkdir -p "$HELPER/Contents/MacOS"
    cp "$BIN" "$HELPER/Contents/MacOS/$NAME"
    chmod +x "$HELPER/Contents/MacOS/$NAME"
    write_plist "$NAME" "$HELPER"
done

# **A real Developer ID is what keeps a TCC grant across an update.** macOS
# keys a privacy grant to the code requirement, and an ad-hoc bundle's
# requirement is its CDHash: every rebuilt or reinstalled host is a different
# app to tccd, so Full Disk Access has to be granted again. The identity is
# resolved the way the client's release is - FORGE_SIGN_IDENTITY, then
# APPLE_SIGNING_IDENTITY, then the first Developer ID Application identity the
# machine holds. With none, the install fails rather than shipping an ad-hoc
# host; FORGE_BROWSER_ADHOC=1 is the explicit local-development escape, and it
# wins even when an identity is present so tests and scratch hosts do not spend
# a timestamp round-trip each.
ADHOC=0
IDENTITY=""
if [ "${FORGE_BROWSER_ADHOC:-0}" = "1" ]; then
    ADHOC=1
    echo "[WARN] FORGE_BROWSER_ADHOC=1: the browser host stays ad-hoc signed;" \
        "macOS treats every rebuild as a new app and re-prompts for TCC access" >&2
else
    IDENTITY="${FORGE_SIGN_IDENTITY:-${APPLE_SIGNING_IDENTITY:-}}"
    if [ -z "$IDENTITY" ]; then
        # `|| true`: a locked or unavailable keychain makes this exit non-zero,
        # and an optional probe must not take the script down under `set -e`.
        IDENTITY=$(security find-identity -v -p codesigning 2>/dev/null \
            | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -1 || true)
    fi
    if [ -z "$IDENTITY" ]; then
        echo "[ERROR] no Developer ID identity to sign the browser host" >&2
        echo "        set FORGE_SIGN_IDENTITY (or APPLE_SIGNING_IDENTITY) to a" \
            "'Developer ID Application' identity, or set FORGE_BROWSER_ADHOC=1" \
            "for a local ad-hoc host" >&2
        exit 3
    fi
fi
if [ "$ADHOC" = 0 ] && [ ! -f "$ROOT/scripts/browser-host-entitlements.plist" ]; then
    echo "[ERROR] the browser host entitlements are missing:" \
        "$ROOT/scripts/browser-host-entitlements.plist" >&2
    exit 3
fi

ENTITLEMENTS="$ROOT/scripts/browser-host-entitlements.plist"

sign() {
    local target="$1" with_entitlements="${2:-0}"
    if [ "$ADHOC" = 1 ]; then
        codesign --force --sign - "$target" >/dev/null 2>&1
        return
    fi
    if [ "$with_entitlements" = 1 ]; then
        # A timestamp needs the network. A machine that cannot reach the TSA
        # still gets a usable signature, and the read-back below is what gates
        # the install.
        # The fallback is not silenced: a failure that survives both attempts
        # has to say why, the way install.sh's library signing does.
        codesign --force --options runtime --timestamp \
            --entitlements "$ENTITLEMENTS" --sign "$IDENTITY" "$target" >/dev/null 2>&1 \
            || codesign --force --options runtime --timestamp=none \
                --entitlements "$ENTITLEMENTS" --sign "$IDENTITY" "$target"
    else
        codesign --force --options runtime --timestamp --sign "$IDENTITY" "$target" >/dev/null 2>&1 \
            || codesign --force --options runtime --timestamp=none --sign "$IDENTITY" "$target"
    fi
}

# Nested code first, then the bundle that seals it. The framework's own
# libraries are signed before the framework: hardened runtime checks library
# validation at load, so an ad-hoc library beside a Developer ID binary stops
# the host from starting.
FRAMEWORK="$APP/Contents/Frameworks/Chromium Embedded Framework.framework"
for library in "$FRAMEWORK"/Libraries/*.dylib; do
    [ -e "$library" ] || continue
    sign "$library" || {
        echo "[ERROR] $library could not be signed" >&2
        exit 3
    }
done
sign "$FRAMEWORK" || {
    echo "[ERROR] the CEF framework could not be signed" >&2
    exit 3
}
for SUFFIX in "Helper (GPU)" "Helper (Renderer)" "Helper (Plugin)" "Helper (Alerts)" "Helper"; do
    # The helpers re-enter this same executable, so each carries the JIT
    # entitlements its renderer needs under the hardened runtime.
    sign "$APP/Contents/Frameworks/$MAIN $SUFFIX.app" 1 || {
        echo "[ERROR] the helper app for '$SUFFIX' could not be signed" >&2
        exit 3
    }
done
sign "$APP" 1 || {
    echo "[ERROR] the browser host bundle could not be signed" >&2
    exit 3
}
if ! codesign --verify --deep --strict "$APP" >/dev/null 2>&1; then
    echo "[ERROR] the staged browser host bundle does not verify" >&2
    exit 3
fi
if [ "$ADHOC" = 0 ]; then
    SIGNATURE_CHECK="$ROOT/scripts/browser_host_signature.sh"
    team="$("$SIGNATURE_CHECK" "$APP")" || {
        echo "[ERROR] the browser host did not read back a TeamIdentifier after signing with $IDENTITY" >&2
        exit 3
    }
    # **Every nested object must carry the same team.** The outer bundle's
    # read-back alone would pass a nested object signed by something else,
    # while library validation then refuses to load it at launch.
    nested_objects=("$FRAMEWORK")
    for SUFFIX in "Helper (GPU)" "Helper (Renderer)" "Helper (Plugin)" "Helper (Alerts)" "Helper"; do
        nested_objects+=("$APP/Contents/Frameworks/$MAIN $SUFFIX.app")
    done
    for nested in "${nested_objects[@]}"; do
        nested_team="$("$SIGNATURE_CHECK" "$nested")" || {
            echo "[ERROR] $nested did not read back a TeamIdentifier after signing with $IDENTITY" >&2
            exit 3
        }
        if [ "$nested_team" != "$team" ]; then
            echo "[ERROR] $nested is on team $nested_team, expected $team" >&2
            exit 3
        fi
    done
    echo "[OK] browser host signed with $IDENTITY (TeamIdentifier $team)"
fi

# **Keyed by version, so an install never replaces the bundle a live server
# is using.** The server resolves its own version's directory; the old ones
# are pruned by the next server boot, not here.
mkdir -p "$INSTALL_DIR/$VERSION"
BUNDLE="$INSTALL_DIR/$VERSION/$MAIN.app"
rm -rf "$BUNDLE"
cp -R "$APP" "$BUNDLE"

echo "[OK] browser host staged at $BUNDLE (version $VERSION)"
