#!/bin/bash
# Builds/updates the Sparkle appcast (with delta updates) for a folder of DuoDeck-<version>.zip files.
#   appcast.sh <archives-dir> <download-url-prefix> [ed-private-key-file]
# Keep every released zip in <archives-dir>; generate_appcast writes appcast.xml and a .delta file per older
# version next to them. With no key file the key is read from the login keychain (Sparkle's `generate_keys`).
set -euo pipefail
DIR=${1:?archives dir}; PREFIX=${2:?download url prefix, e.g. https://example.com/releases/}; KEY=${3:-}
TOOLS=$(cd "$(dirname "$0")/.." && pwd)/target/pkg-cache/sparkle/x/bin
[ -x "$TOOLS/generate_appcast" ] || { echo "Run package.sh once first (it downloads Sparkle)." >&2; exit 1; }
"$TOOLS/generate_appcast" ${KEY:+--ed-key-file "$KEY"} --download-url-prefix "$PREFIX" -o "$DIR/appcast.xml" "$DIR"
