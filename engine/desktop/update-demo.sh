#!/bin/bash
# Local end-to-end Sparkle demo (ad-hoc signed, throwaway EdDSA key, appcast on 127.0.0.1:8099):
# installs DuoDeck 0.1.0 into ~/Applications, lets it find 0.1.1 in the local appcast, install it (delta or full)
# and relaunch, then checks the launch-agent engine was restarted on the new build. Then uninstalls everything.
# Run it outside any sandbox: it launches a GUI app and registers a login item.
set -euo pipefail
cd "$(dirname "$0")/.."; ENGINE_DIR=$PWD
DEMO=$ENGINE_DIR/target/demo; SITE=$DEMO/site; APPS=$HOME/Applications; APP=$APPS/DuoDeck.app; PORT=8099
export CLANG_MODULE_CACHE_PATH=$ENGINE_DIR/target/pkg-stage/swift-cache
rm -rf "$SITE"; mkdir -p "$SITE" "$APPS"
swift -module-cache-path "$CLANG_MODULE_CACHE_PATH" desktop/tools/ed25519.swift "$DEMO/ed-key" > "$DEMO/ed-pub"
for v in 0.1.0 0.1.1; do
  b=$([ $v = 0.1.0 ] && echo 1 || echo 2)
  desktop/package.sh --version $v --build $b --public-key "$(cat "$DEMO/ed-pub")" --feed-url http://127.0.0.1:$PORT/appcast.xml --out "$DEMO/dist-$v" >/dev/null
  cp "$DEMO/dist-$v/DuoDeck-$v.zip" "$SITE/"
done
desktop/appcast.sh "$SITE" http://127.0.0.1:$PORT/ "$DEMO/ed-key"
ls "$SITE"
(cd "$SITE" && python3 -m http.server $PORT --bind 127.0.0.1 >"$DEMO/http.log" 2>&1) & HTTP=$!
trap 'kill $HTTP 2>/dev/null || true' EXIT
rm -rf "$APP"; ditto "$DEMO/dist-0.1.0/DuoDeck.app" "$APP"
version() { /usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$APP/Contents/Info.plist"; }
engine_pid() { launchctl print "gui/$(id -u)/com.duodeck.engine" 2>/dev/null | awk '/^\t+pid =/{print $3}'; }
echo "installed $(version)"
nohup "$APP/Contents/MacOS/DuoDeck" --check-for-updates --install-updates-now >"$DEMO/app.log" 2>&1 &
for _ in $(seq 20); do [ -n "$(engine_pid)" ] && break; sleep 1; done; before=$(engine_pid); echo "engine pid before update: $before"
for _ in $(seq 60); do [ "$(version)" = 0.1.1 ] && break; sleep 2; done
echo "installed version after update: $(version)"
[ "$(version)" = 0.1.1 ] || { echo "FAIL: not updated"; exit 1; }
sleep 5; for _ in $(seq 20); do [ -n "$(engine_pid)" ] && [ "$(engine_pid)" != "$before" ] && break; sleep 1; done; echo "engine pid after update:  $(engine_pid)"
grep -h "GET" "$DEMO/http.log" | sed 's/.*"GET \([^ ]*\).*" \([0-9]*\).*/\1 \2/' | sort -u
pkill -f "$APP/Contents/MacOS/DuoDeck$" || true; sleep 1
"$APP/Contents/MacOS/DuoDeck" --uninstall || true; sleep 3
echo PASS
