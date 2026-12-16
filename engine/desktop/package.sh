#!/bin/bash
# Builds DuoDeck.app (menu-bar app + embedded engine + bundled Node + Sparkle) and DuoDeck-<version>.dmg / .zip.
# See docs/DESKTOP-DISTRIBUTION.md. No Xcode project, Gradle or package manager needed.
#
#   package.sh [--dev] [--version X.Y.Z] [--build N] [--sign developer-id|"<identity name or SHA-1>"|adhoc]
#              [--notarize] [--universal] [--feed-url URL] [--public-key BASE64] [--out DIR]
#
# Default: release build, ad-hoc signed (testing only). `--sign developer-id` picks the Developer ID Application
# identity from the keychains (the first signature may need an interactive Keychain "Allow"; it blocks without a login session). Writes engine/target/dist/{DuoDeck.app,DuoDeck-X.Y.Z.dmg,DuoDeck-X.Y.Z.zip}. --dev: debug engine, ad-hoc, app only.
# Never prints secrets: notarization reads the App Store Connect API key variables from the dotenv file named by DUODECK_ASC_ENV (ASC_KEY_PATH, ASC_KEY_ID, ASC_ISSUER_ID) in a subshell.
set -euo pipefail
cd "$(dirname "$0")/.."            # engine/
ENGINE_DIR=$PWD

SPARKLE_VERSION=2.11.0
SPARKLE_SHA256=34940e60a4f8a0b1c3bcbb8a6ecc15a0708b55d0b667e9a3bfc732df354bb89e
NODE_VERSION=24.24.0
NODE_SHA256_ARM64=a729e07b7a04780eaf657544ab0a6d6c25a64a06f835cbc4caf50d9fe4126e14
NODE_SHA256_X64=584e8ea7a28ae61bd74d550c23883026b6febf7c0def35588a0ff62128875272

DEV=0; VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1); BUILD=1; SIGN=adhoc; NOTARIZE=0; UNIVERSAL=0
FEED_URL=${DUODECK_FEED_URL:-https://github.com/orlando-umbrella/duodeck-desktop/releases/latest/download/appcast.xml}
PUBLIC_KEY=${DUODECK_SU_PUBLIC_KEY:-}; OUT=$ENGINE_DIR/target/dist
while [ $# -gt 0 ]; do
  case $1 in
    --dev) DEV=1 ;; --notarize) NOTARIZE=1 ;; --universal) UNIVERSAL=1 ;;
    --version) VERSION=$2; shift ;; --build) BUILD=$2; shift ;; --sign) SIGN=$2; shift ;;
    --feed-url) FEED_URL=$2; shift ;; --public-key) PUBLIC_KEY=$2; shift ;; --out) OUT=$2; shift ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac; shift
done
[ "$DEV" = 1 ] && { SIGN=adhoc; OUT=$ENGINE_DIR/target; }
# Only builds that sign for distribution need the update key; an ad-hoc build runs without automatic updates.
[ "$DEV" = 1 ] || [ "$SIGN" = adhoc ] || [ -n "$PUBLIC_KEY" ] || { echo "Distribution builds need --public-key (or DUODECK_SU_PUBLIC_KEY): the Sparkle EdDSA public key." >&2; exit 2; }
if [ "$SIGN" = developer-id ]; then
  SIGN=$(security find-identity -p codesigning | awk '/Developer ID Application/{print $2; exit}')
  [ -n "$SIGN" ] || { echo "No Developer ID Application identity in the keychains." >&2; exit 2; }
fi
[ "$NOTARIZE" = 0 ] || [ "$SIGN" != adhoc ] || { echo "--notarize needs a Developer ID identity." >&2; exit 2; }

# --- pinned downloads (cached in engine/target/pkg-cache, checked against SHA-256) ---
CACHE=$ENGINE_DIR/target/pkg-cache; mkdir -p "$CACHE/sparkle" "$CACHE/node"
fetch() { # url file sha
  [ -f "$2" ] || curl -fsSL -o "$2" "$1"
  echo "$3  $2" | shasum -a 256 -c - >/dev/null || { echo "checksum mismatch: $2" >&2; rm -f "$2"; exit 1; }
}
fetch "https://github.com/sparkle-project/Sparkle/releases/download/$SPARKLE_VERSION/Sparkle-$SPARKLE_VERSION.tar.xz" "$CACHE/sparkle/Sparkle-$SPARKLE_VERSION.tar.xz" $SPARKLE_SHA256
# Check the module map, not just the folder: a CI cache restore can bring back the framework without its symlinks.
[ -f "$CACHE/sparkle/x/Sparkle.framework/Modules/module.modulemap" ] || { rm -rf "$CACHE/sparkle/x"; mkdir -p "$CACHE/sparkle/x"; tar -xf "$CACHE/sparkle/Sparkle-$SPARKLE_VERSION.tar.xz" -C "$CACHE/sparkle/x"; }
SPARKLE=$CACHE/sparkle/x
node_for() { # arch -> path of node binary
  local arch=$1 sha; [ "$arch" = arm64 ] && sha=$NODE_SHA256_ARM64 || sha=$NODE_SHA256_X64
  local tgz=$CACHE/node/node-v$NODE_VERSION-darwin-$arch.tar.gz
  fetch "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-darwin-$arch.tar.gz" "$tgz" "$sha"
  if [ ! -f "$CACHE/node/node-$arch" ]; then
    tar -xzf "$tgz" -C "$CACHE/node" --strip-components=2 "node-v$NODE_VERSION-darwin-$arch/bin/node"
    mv "$CACHE/node/node" "$CACHE/node/node-$arch"
  fi
  echo "$CACHE/node/node-$arch"
}

# --- engine ---
STAGE=$ENGINE_DIR/target/pkg-stage; rm -rf "$STAGE"; mkdir -p "$STAGE"
MODE=release; CARGO_FLAGS=--release; SWIFT_FLAGS=(-O)
[ "$DEV" = 1 ] && { MODE=debug; CARGO_FLAGS=; SWIFT_FLAGS=(-O -DDEBUG); }
ARCHS=(arm64); [ "$UNIVERSAL" = 1 ] && ARCHS=(arm64 x86_64)
rust_triple() { [ "$1" = arm64 ] && echo aarch64-apple-darwin || echo x86_64-apple-darwin; }
for arch in "${ARCHS[@]}"; do
  # shellcheck disable=SC2086
  # DUODECK_VERSION: the engine reports the release number (engine.info engineVersion), not Cargo's 0.1.0.
  DUODECK_VERSION=$VERSION CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$ENGINE_DIR/target/pkg" \
    "${CARGO:-$(command -v cargo || echo "$HOME/.cargo/bin/cargo")}" build $CARGO_FLAGS --target "$(rust_triple $arch)"
done

# --- app bundle ---
# The engine is the process that posts input events, so it is the one macOS lists under Accessibility. It lives in its
# own helper app named "DuoDeck" (bundle id com.duodeck.engine) so that is one recognisable entry that has the app icon
# and survives updates: macOS matches the signature identifier + Developer ID, and both stay the same.
APP=$OUT/DuoDeck.app; rm -rf "$APP"; mkdir -p "$APP/Contents"/{MacOS,Frameworks,Resources,Library/LaunchAgents}
HELPER=$APP/Contents/Library/LoginItems/DuoDeck\ Engine.app; mkdir -p "$HELPER/Contents"/{MacOS,Resources}
sed "s|@VERSION@|$VERSION|g; s|@BUILD@|$BUILD|g; s|@FEED_URL@|$FEED_URL|g; s|@SU_PUBLIC_KEY@|$PUBLIC_KEY|g" desktop/package/Info.plist > "$APP/Contents/Info.plist"
sed "s|@VERSION@|$VERSION|g; s|@BUILD@|$BUILD|g" desktop/package/engine-Info.plist > "$HELPER/Contents/Info.plist"
cp desktop/package/com.duodeck.engine.plist "$APP/Contents/Library/LaunchAgents/"
join_arch() { # output, inputs... (lipo when universal)
  local out=$1; shift; if [ $# -gt 1 ]; then lipo -create "$@" -output "$out"; else cp "$1" "$out"; fi
}
engines=(); nodes=(); mains=()
for arch in "${ARCHS[@]}"; do
  engines+=("$ENGINE_DIR/target/pkg/$(rust_triple $arch)/$MODE/duodeck-engine"); nodes+=("$(node_for $arch)")
  mkdir -p "$STAGE/$arch"
  swiftc -parse-as-library "${SWIFT_FLAGS[@]}" -target "$arch-apple-macos14.0" -module-cache-path "$STAGE/swift-cache" desktop/DuoDeck.swift desktop/EngineState.swift desktop/UpdateState.swift \
    -o "$STAGE/$arch/DuoDeck" -F "$SPARKLE" -framework Sparkle -Xlinker -rpath -Xlinker @executable_path/../Frameworks \
    -framework AppKit -framework SwiftUI -framework CoreImage -framework ServiceManagement
  mains+=("$STAGE/$arch/DuoDeck")
done
join_arch "$APP/Contents/MacOS/DuoDeck" "${mains[@]}"
join_arch "$HELPER/Contents/MacOS/duodeck-engine" "${engines[@]}"
join_arch "$HELPER/Contents/MacOS/node" "${nodes[@]}"   # next to the engine, which looks for it there
ditto "$SPARKLE/Sparkle.framework" "$APP/Contents/Frameworks/Sparkle.framework"
rm -rf "$APP/Contents/Frameworks/Sparkle.framework/Versions/B/XPCServices"   # only needed by sandboxed apps; DuoDeck is not (it posts input events)
# App icon (1024px PNG, see NOTICE for the trademark note), converted to .icns.
ICON=desktop/package/AppIcon.png
if [ -f "$ICON" ]; then
  if [ ! -f "$CACHE/AppIcon.icns" ] || [ "$ICON" -nt "$CACHE/AppIcon.icns" ]; then
    SET=$STAGE/AppIcon.iconset; swift desktop/tools/iconset.swift "$ICON" "$SET"; iconutil -c icns "$SET" -o "$CACHE/AppIcon.icns"
  fi
  cp "$CACHE/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"; cp "$CACHE/AppIcon.icns" "$HELPER/Contents/Resources/AppIcon.icns"
fi

# --- sign, inside out ---
# Hardened runtime (needed for notarization) enforces library validation, which rejects ad-hoc signed frameworks: ad-hoc builds skip it.
if [ "$SIGN" = adhoc ]; then TS=(--timestamp=none); RT=(); ID=-; else TS=(--timestamp); RT=(--options runtime); ID=$SIGN; fi
sign() { local out; out=$(codesign --force --sign "$ID" ${RT[@]+"${RT[@]}"} "${TS[@]}" "$@" 2>&1) || { echo "$out" >&2; exit 1; }; }
FW=$APP/Contents/Frameworks/Sparkle.framework/Versions/B
sign "$FW/Autoupdate"; sign "$FW/Updater.app"; sign "$APP/Contents/Frameworks/Sparkle.framework"
sign --entitlements desktop/package/node.entitlements -i com.duodeck.node "$HELPER/Contents/MacOS/node"
# The engine runs osascript (appearance, Music, Spotify); under the hardened runtime macOS only asks for Automation with this entitlement.
sign --entitlements desktop/package/engine.entitlements -i com.duodeck.engine "$HELPER"
sign "$APP"
codesign --verify --deep --strict "$APP"
echo "signed: $([ "$SIGN" = adhoc ] && echo ad-hoc || echo "Developer ID ($SIGN)")"

[ "$DEV" = 1 ] && { echo "$APP"; exit 0; }

# --- notarize (app, then dmg) ---
notarize() { # file
  ( : "${DUODECK_ASC_ENV:?--notarize needs DUODECK_ASC_ENV (dotenv file with ASC_KEY_PATH, ASC_KEY_ID, ASC_ISSUER_ID)}"
    set -a; . "$DUODECK_ASC_ENV"; set +a
    xcrun notarytool submit "$1" --key "$ASC_KEY_PATH" --key-id "$ASC_KEY_ID" --issuer "$ASC_ISSUER_ID" --wait )
}
if [ "$NOTARIZE" = 1 ]; then
  ditto -c -k --keepParent "$APP" "$STAGE/notarize.zip"; notarize "$STAGE/notarize.zip"; xcrun stapler staple "$APP"
fi

# --- dmg + update zip ---
DMG=$OUT/DuoDeck-$VERSION.dmg; ZIP=$OUT/DuoDeck-$VERSION.zip; rm -f "$DMG" "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"            # what Sparkle downloads (deltas are built from these)
mkdir -p "$STAGE/dmg"; cp -R "$APP" "$STAGE/dmg/"; ln -s /Applications "$STAGE/dmg/Applications"
hdiutil create -quiet -volname "DuoDeck" -srcfolder "$STAGE/dmg" -fs HFS+ -format UDZO "$DMG"
[ "$SIGN" = adhoc ] || codesign --force --sign "$ID" "${TS[@]}" "$DMG"
if [ "$NOTARIZE" = 1 ]; then notarize "$DMG"; xcrun stapler staple "$DMG"; fi
echo "$DMG"; echo "$ZIP"
