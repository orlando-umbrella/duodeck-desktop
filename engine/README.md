# DuoDeck engine

The Rust engine that runs on the computer. It hosts Elgato Stream Deck SDK
plugins (Node.js or native executables) and serves the phone over the LAN with
the API in [`docs/PROTOCOL.md`](../docs/PROTOCOL.md). It is implemented from
Elgato's public [WebSocket reference](https://docs.elgato.com/streamdeck/sdk/references/websocket/plugin/)
and manifest documentation, with no code from GPL projects.

The macOS menu-bar app ([`desktop/`](desktop/README.md)) launches and controls
the engine; this document is about running and testing the engine itself. The
trust and security model is in the [top-level README](../README.md#trust-and-security-model).

## What it does

- **Plugin host.** Discovers `.sdPlugin` bundles, starts each plugin with a small
  environment allow-list, and speaks the plugin side of the SDK on a loopback-only
  WebSocket (random port, per-launch registration token, requests with an `Origin`
  header refused).
- **Phone API.** `wss://<host>:7878/v0`, a self-signed certificate kept across
  restarts, mandatory authentication on every connection. Advertised over Bonjour
  as `_duodeck._tcp`.
- **Pairing.** By QR (certificate fingerprint pinned before any bytes) or by a
  6-digit confirmation code shown only on the Mac. Tokens are stored as SHA-256
  hashes; phones can be revoked. See the protocol and security notes for the
  difference in protection between the two ways.
- **Slot relay.** The phone owns profiles and buttons and sends the visible ones with
  `slots.show`; the engine routes input to plugins and renders back. A profile
  file on the engine is optional and only used by older clients.
- **Dials and touch strip.** Encoder slots, `dialRotate` / `dialDown` / `dialUp` /
  `touchTap`, feedback layouts and trigger descriptions.
- **Property inspectors.** Plugin settings pages are served over HTTPS on the same
  port behind short-lived, slot-bound URLs.
- **Plugin management.** Browse the [catalogue](../catalogue/), install, update and
  remove plugins. Downloads are checked against a pinned SHA-256, size-capped and
  extracted with path containment.
- **Built-in computer actions.** Open a link, open an app, run a Shortcut, paste text,
  hotkey, media key, plus pointer and keyboard input and the installed-apps list
  (macOS; paste, hotkey and input need the Accessibility permission).

## Build and run

Requirements: Rust stable, and Node.js 24+ on `PATH` for JavaScript plugins (the
packaged app bundles Node). If `cargo` is not found, add `~/.cargo/bin` to `PATH`.

```sh
cargo build --manifest-path engine/Cargo.toml
cargo test --manifest-path engine/Cargo.toml
cargo run --manifest-path engine/Cargo.toml -- --profile engine/examples/profile.json
```

Pairing needs the menu-bar app (it shows the QR and the confirmation code), so for
day-to-day use build `./engine/desktop/build.sh` and open `engine/target/DuoDeck.app`.
Allow incoming connections and Local Network access if macOS asks.

### Options

| Option | Meaning |
|---|---|
| `--listen IP:PORT` | Phone API address (default `0.0.0.0:7878`) |
| `--data-dir DIR` | Where identity, pairing state, plugins, settings and logs live (default `~/Library/Application Support/DuoDeck`). The defaults below follow it. |
| `--plugins DIR` | Plugin bundles (default `<data dir>/Plugins`) |
| `--profile FILE` | Optional profile for older clients (default `<data dir>/profile.json`) |
| `--settings FILE` | Instance and global plugin settings (default `<data dir>/settings.json`) |
| `--catalogue PATH\|URL` | Plugin catalogue (default: the embedded one; also `DUODECK_CATALOGUE`) |
| `--pair-host HOST` | LAN host or address to put in the pairing QR on multihomed Macs |
| `--no-mdns` | Do not advertise over Bonjour |
| `--log` | Write stdout/stderr to `<data dir>/Logs/engine.log` (used by the launch agent) |
| `--insecure-dev` | Plain WS/HTTP for local tests only. Authentication stays mandatory. |

Environment: `DUODECK_NODE` selects the Node executable; `DUODECK_COMPUTER_NAME`
overrides the advertised computer name (otherwise the name from System Settings,
`scutil --get ComputerName`); `DUODECK_INPUT_SINK=<file>` logs resolved input events
as JSON lines instead of posting them (tests). Ctrl-C stops the engine and reaps its
plugin children.

## The example counter plugin

`examples/counter/` is Elgato's counter template (author DuoDeck, UUID
`com.duodeck.counter`), generated with `@elgato/cli`; its lockfile resolves
`@elgato/streamdeck` 3.0.8 and Elgato's MIT licence is included. Built bundles and
`node_modules` are not committed. Build and install it:

```sh
(cd engine/examples/counter && npm ci && npm run build)
mkdir -p "$HOME/Library/Application Support/DuoDeck/Plugins"
cp -R engine/examples/counter/com.duodeck.counter.sdPlugin \
  "$HOME/Library/Application Support/DuoDeck/Plugins/"
```

`examples/profile.json` maps slot 0 to its increment action (keys are row-major
positions, values are manifest action UUIDs; an unknown action fails startup).
Plugins from the catalogue are installed from the phone instead of by hand.

## Tests

`cargo test` covers the protocol envelopes, pairing and security, slot routing,
the plugin lifecycle, settings, dials, inspectors, installation and bundle path
containment. CI also runs `cargo fmt --check` and `cargo clippy -- -D warnings`.

End-to-end scripts in `tools/` start real engine processes in temporary data
directories on free loopback ports with `--insecure-dev`, and need Node 22+ (it
provides the WebSocket client) and `cargo build` first. The helpers are in
`tools/e2e-lib.mjs` and `tools/engine-test.mjs`.

```sh
node engine/tools/test-counter.mjs              # real counter plugin 0 -> 1, engine restart, 1 -> 2
node engine/tools/test-counter-slots.mjs        # slot relay, slot.settings, willDisappear, activity
node engine/tools/test-connection-resilience.mjs  # rejected slots.show, plugin.install while connected
node engine/tools/test-apps.mjs                 # engine.apps with icons, open-app by bundle id   (macOS)
node engine/tools/test-input.mjs                # pointer and keyboard events, logged to a sink  (macOS)
node engine/tools/test-input.mjs --real         # also moves the real cursor and back (needs Accessibility)
```

These need extra packages, installed outside the repository:

```sh
npm install --prefix /tmp/duodeck-test ws @noble/curves
DUODECK_TEST_MODULES=/tmp/duodeck-test node engine/tools/test-pair-code.mjs  # code pairing (CPace), relay, limits, deny
DUODECK_TEST_MODULES=/tmp/duodeck-test node engine/tools/test-pairing.mjs   # TLS pinning, revocation
DUODECK_TEST_MODULES=/tmp/duodeck-test node engine/tools/test-dials.mjs     # dials, strip, catalogue OBS plugin
# test-inspectors.mjs additionally needs Playwright's headless Chromium (see its header)
```

The macOS-only scripts use the real Accessibility API, NSWorkspace and `open`, so run
them outside a sandbox. `tools/fake-phone.mjs` is a minimal client for poking at a
development engine started with `--insecure-dev`; set `DUODECK_DATA_DIR` to that
engine's data directory so it can pair through the local control channel.

## Supported and unsupported SDK surface

Implemented (see the protocol for how each maps to phone messages):

- Plugin registration; `deviceDidConnect` / `deviceDidDisconnect` / `deviceDidChange`;
  `willAppear` / `willDisappear`; `keyDown` / `keyUp`; `dialRotate` / `dialDown` /
  `dialUp` / `touchTap`.
- `setImage` (bundle file or data URL), `setTitle`, `setState`, `setFeedback`,
  `setFeedbackLayout`, `setTriggerDescription`; manifest default images, titles and
  per-state overrides. Software-only targets are ignored.
- `showOk` / `showAlert`.
- `setSettings` / `getSettings` / `didReceiveSettings`, `setGlobalSettings` /
  `getGlobalSettings` / `didReceiveGlobalSettings`, with SDK request IDs. Plugin-wide
  settings are saved after every write (temporary file and rename); per-button
  settings belong to the phone and are kept in memory only.
- `propertyInspectorDidAppear` / `Disappear`, `sendToPlugin`, `sendToPropertyInspector`.
- `logMessage` to stderr; `openUrl` opens http(s) links in the default browser.
- Node.js plugins (the engine's Node, not a per-manifest version) and native executables
  chosen by the manifest's `CodePath` for this OS and architecture.

Not implemented:

- HTML plugin runtimes, DRM, resource management, monitored application
  launch/termination, deep links, `systemDidWakeUp`, `titleParametersDidChange`,
  `switchToProfile`, Neo infobar support.
- Keys only up to 256 slots (at most 32 rows or columns), plus dial and strip slots.
- Automatic restart of a crashed plugin; logs report unsupported commands.
- Windows and Linux builds (the engine compiles and its tests run on Linux, but computer
  actions, input and the menu-bar app are macOS only).

The SDK host info identifies a Stream Deck 7.1-compatible environment. That is a
compatibility target, not a claim of full SDK compatibility.
