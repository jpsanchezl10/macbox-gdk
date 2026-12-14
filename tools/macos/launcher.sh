#!/bin/sh
# Build and launch the macOS pregame settings window. No third-party UI deps.
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SOURCE="$ROOT/tools/macos/launcher.swift"
UI="$ROOT/tools/macos/launcher.html"
CACHE="$HOME/Library/Caches/macbox-gdk/launcher"
BIN="$CACHE/macbox-launcher"

if [ "$(uname -s)" != "Darwin" ]; then
    echo "MacBox launcher: the graphical menu requires macOS; use ./macbox.sh run instead" >&2
    exit 1
fi
if ! command -v xcrun >/dev/null 2>&1; then
    echo "MacBox launcher: install Xcode Command Line Tools (xcode-select --install)" >&2
    exit 1
fi
[ -f "$UI" ] || { echo "MacBox launcher: missing $UI" >&2; exit 1; }
mkdir -p "$CACHE"

# Recompile only when the native host changes. The HTML is read at runtime.
if [ ! -x "$BIN" ] || [ "$SOURCE" -nt "$BIN" ]; then
    TMP="$CACHE/macbox-launcher-$$"
    trap 'rm -f "$TMP"' EXIT HUP INT TERM
    echo "macbox: building native game launcher (first launch only)"
    xcrun swiftc -O -framework AppKit -framework WebKit -framework GameController \
        "$SOURCE" -o "$TMP"
    chmod 700 "$TMP"
    mv -f "$TMP" "$BIN"
    trap - EXIT HUP INT TERM
fi

exec "$BIN" "$ROOT" "$@"
