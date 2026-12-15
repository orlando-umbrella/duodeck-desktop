#!/bin/bash
# Packs every first-party plugin (plugins/<name>/<uuid>.sdPlugin) into dist/<uuid>.streamDeckPlugin and prints the
# SHA-256 and size the catalogue pins. Deterministic: sorted entries, fixed timestamps, no extra attributes, so the same
# source gives the same hash on any machine. CI runs this (.github/workflows/plugins.yml); uploading the archive to a
# release and adding the catalogue entry is a release step (docs/DESKTOP-DISTRIBUTION.md).
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=${1:-dist}
mkdir -p "$OUT"
shopt -s nullglob
bundles=(plugins/*/*.sdPlugin)
[ ${#bundles[@]} -gt 0 ] || { echo "no plugins/*/*.sdPlugin bundles" >&2; exit 1; }
for bundle in "${bundles[@]}"; do
  uuid=$(basename "$bundle" .sdPlugin)
  manifest_uuid=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["UUID"])' "$bundle/manifest.json")
  [ "$uuid" = "$manifest_uuid" ] || { echo "$bundle: folder name and manifest UUID ($manifest_uuid) differ" >&2; exit 1; }
  if find "$bundle" -name node_modules -o -name '.*' -not -name '.' | grep -q .; then
    echo "$bundle: no node_modules or hidden files in a first-party bundle" >&2; exit 1
  fi
  # Startup smoke test: the plugin must start and register against a local fake socket.
  node plugins/smoke.mjs "$bundle" || { echo "$bundle: failed the startup smoke test" >&2; exit 1; }
  archive=$(cd "$OUT" && pwd)/$uuid.streamDeckPlugin
  stage=$(mktemp -d "${TMPDIR:-/tmp}/pack.XXXXXX")
  cp -R "$bundle" "$stage/"
  find "$stage" -exec env TZ=UTC touch -h -t 198001010000 {} +
  rm -f "$archive"
  (cd "$stage" && find "$uuid.sdPlugin" -print | LC_ALL=C sort | TZ=UTC zip -X -D -q -@ "$archive")
  rm -rf "$stage"
  if command -v sha256sum >/dev/null; then sha=$(sha256sum "$archive" | cut -d' ' -f1); else sha=$(shasum -a 256 "$archive" | cut -d' ' -f1); fi
  size=$(wc -c < "$archive" | tr -d ' ')
  echo "$uuid  sha256=$sha  sizeBytes=$size  $OUT/$uuid.streamDeckPlugin"
done
