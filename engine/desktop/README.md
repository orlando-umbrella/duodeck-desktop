# macOS settings app

**Distribution** (one signed dmg, bundled Node, Sparkle updates, launch-agent engine) is described in
[docs/DESKTOP-DISTRIBUTION.md](../../docs/DESKTOP-DISTRIBUTION.md): `package.sh` builds `DuoDeck.dmg`,
`appcast.sh` builds the update feed, `update-demo.sh` runs a local update end to end. The notes below cover the
quick dev build (`build.sh`), where the engine is a child of the app instead of a launch agent and Node comes
from the bundle or Homebrew.

`./engine/desktop/build.sh` builds the engine and an ad-hoc signed
`engine/target/DuoDeck.app`. Open that app (macOS 14+) to launch the engine,
show settings, and install the menu-bar item. Closing settings leaves the engine
running; Quit DuoDeck interrupts it so it can reap its plugins. Do not run a
separate CLI engine on port 7878 at the same time. Node.js 24+ must be installed
for JS plugins in dev builds (the packaged app bundles Node 24); Finder/login launches resolve the standard Homebrew Node paths
when DUODECK_NODE is unset. Use DUODECK_DATA_DIR for an isolated UI capture/test directory.

This is a native AppKit status item and SwiftUI settings window, using CoreImage
for QR rendering and SMAppService for Start at login. It needs no Tauri, browser
runtime, Node frontend, Xcode project or extra Swift package. The small UI has
one orange accent and uses platform controls, typography, spacing and dark mode.
It shows only the QR, paired phones and the requested Mac
settings; there are no tabs, transport controls, duplicate totals or QR secrets
printed as labels. The pairing code is minted only while the window is open.

The app launches its bundled Rust engine, directs engine stdout/stderr into
Application Support/DuoDeck/Logs/engine.log, and accesses its private loopback
control endpoint using the 0600 control file. Pairing/revocation audit events
also live in Application Support/DuoDeck/security.log. Open logs reveals Logs. Copy link puts the current pairing link
(`duodeck://pair?…`, the same as the QR) on the clipboard for pairing a phone that cannot scan.
Accessibility status comes from the engine (the process posting input; in the
installed app a helper app named "DuoDeck"); the button opens Privacy & Security → Accessibility. Permission and login-item
approval remain macOS-controlled. Start at login uses SMAppService.mainApp;
production distribution needs a stable signed/notarized app in /Applications.
The build script's ad-hoc signature is for local review, not distribution.

For a reproducible capture of the real rendered window (debug builds only, which `build.sh` makes; the capture contains the live pairing QR), run:

```sh
engine/target/DuoDeck.app/Contents/MacOS/DuoDeck --screenshot /tmp/duodeck-settings.png
```

It waits for a live QR, captures the native content view, and quits the app and
its engine. The QR in a screenshot expires after two minutes (or engine exit).
No login-item or Accessibility permission is changed by this capture.

Validate secure pairing with Node 22+ and the installed counter sample:

```sh
npm install --prefix /tmp/duodeck-test ws
DUODECK_TEST_MODULES=/tmp/duodeck-test node engine/tools/test-pairing.mjs
```

The test isolates credentials/plugins/settings under a temporary directory. Its
TLS agent checks the server's DER certificate against the QR fingerprint before
handing the socket to HTTP or WebSocket. It rejects a wrong pin, unpaired hello,
unauthenticated install, wrong/replayed codes, verifies the real counter and
HTTPS inspector, then revokes from a second paired phone and checks live closure,
old-token rejection and inspector invalidation. Unit tests cover expiry,
hash-only persistence, restart and stable certificate identity, and the per-address limits of confirmation-code pairing. QR codes carry 244 random bits and expire, so claims have no attempt limiter.
Existing counter/dial/inspector harnesses explicitly request `--insecure-dev`,
pair through the private local control channel, and include the token in hello.

A phone that found this Mac over Bonjour asks to pair: the window comes forward with a card showing the
phone's name and a 6-digit code to type on the phone (or "Not me" to deny). The code is read from the
engine's loopback control socket and never leaves this window.

The window and the menu say "Starting…" until the engine answers. The engine opens its control endpoint first and
loads identity, plugins and Bonjour afterwards, so a slow start is never mistaken for a dead engine. The decisions
(when to register the login item again, when to restart for Accessibility) are in `EngineState.swift`, tested in CI by
`tests/EngineStateTests.swift`. When updates are looked for and installed is decided in `UpdateState.swift`
(`tests/UpdateStateTests.swift`); docs/DESKTOP-DISTRIBUTION.md, "Updates", describes the rules.
