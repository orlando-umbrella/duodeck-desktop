# DuoDeck engine (Mac)

A Rust host for Elgato Node.js Stream Deck plugins, with the LAN WebSocket API
in [`docs/PROTOCOL.md`](../docs/PROTOCOL.md). Implemented from Elgato's public
[WebSocket reference](https://docs.elgato.com/streamdeck/sdk/references/websocket/plugin/)
and manifest documentation. No OpenDeck code was used.

## Build and run

Install Rust stable and Node.js 24+ (`node` must be on PATH). If `cargo` is not found, add `~/.cargo/bin` to your PATH.

From the repository root:

```sh
cargo build --manifest-path engine/Cargo.toml
cargo test --manifest-path engine/Cargo.toml
```

Install the counter plugin below, then run:

```sh
cargo run --manifest-path engine/Cargo.toml -- --profile engine/examples/profile.json
```

The phone connects to `wss://<Mac LAN address>:7878/v0`, with the self-signed
certificate pinned from the desktop pairing QR and a device token in `hello`.
Build the native menu-bar settings app with `./engine/desktop/build.sh` and open
`engine/target/DuoDeck.app` to pair. See [desktop setup](desktop/README.md).
The engine advertises
`_duodeck._tcp` with `v=0`, `name`, and a persistent engine `id` via Bonjour.
Allow incoming network connections if macOS asks. Plain WS/HTTP requires
`--insecure-dev`; authentication remains mandatory.

Defaults under `~/Library/Application Support/DuoDeck/`:

- `Plugins/*.sdPlugin/`: unpacked plugin bundles.
- `profile.json`: hand-written profile (override with `--profile` above).
- `settings.json`: engine ID, instance settings, and global plugin settings.

The example profile maps position 0 to `com.duodeck.counter.increment`. JSON
keys in `keys` are row-major slot positions and values are manifest action UUIDs.
Only positions within the phone's geometry are visible. An unknown action fails
startup with a diagnostic. Profile edits take effect on engine restart.

Other options: `--plugins DIR`, `--settings FILE`, `--listen IP:PORT`,
`--no-mdns`, `--data-dir DIR` (identity/pairing state), `--pair-host HOST`,
`--insecure-dev`. Use `--listen 0.0.0.0:17878` if 7878 is occupied. `DUODECK_NODE`
selects the Node executable; `DUODECK_COMPUTER_NAME` overrides the advertised
computer name, which otherwise is the friendly name from System Settings > General >
About (`scutil --get ComputerName`), falling back to the network hostname. Ctrl-C stops the engine and reaps its plugin children.

## Install a plugin

A bundle must contain `manifest.json`, a `Nodejs` declaration, and built
JavaScript at `CodePath`. Copy the whole `.sdPlugin` folder into
`~/Library/Application Support/DuoDeck/Plugins/`, put its action UUIDs in the
profile, and restart the engine. Plugins execute with the current user's
permissions. The plugin WebSocket listens only on `127.0.0.1` at a random port;
Node receives the standard `-port`, `-pluginUUID`, `-registerEvent`, and `-info`
arguments and runs with the bundle as its working directory.

### Official counter sample

`examples/counter/` is the official counter template (line endings normalized), generated using
`npx @elgato/cli@1.10.7 create` (author DuoDeck, name Counter, UUID
`com.duodeck.counter`). Its lockfile resolves `@elgato/streamdeck` 3.0.8. Elgato's
MIT license is included. Generated bundles and node_modules are not committed.
Rebuild and install from the repository root:

```sh
(cd engine/examples/counter && npm ci && npm run build)
mkdir -p "$HOME/Library/Application Support/DuoDeck/Plugins"
cp -R engine/examples/counter/com.duodeck.counter.sdPlugin \
  "$HOME/Library/Application Support/DuoDeck/Plugins/"
```

To generate a fresh template instead, run `npx @elgato/cli create` in a scratch
folder, enter the fields above, and build/install the resulting bundle. The
wizard also enables Stream Deck developer mode and creates an Elgato app plugin
symlink; neither is required by DuoDeck. See the
[official creation guide](https://docs.elgato.com/streamdeck/cli/commands/create/).

## Verify the real plugin

For a local development engine explicitly started with `--insecure-dev`, use
its security data directory so the test phone can pair via private local control:

```sh
DUODECK_DATA_DIR="$HOME/Library/Application Support/DuoDeck" node engine/tools/fake-phone.mjs
# Non-default port:
DUODECK_DATA_DIR="$HOME/Library/Application Support/DuoDeck" DUODECK_URL=ws://127.0.0.1:17878/v0 node engine/tools/fake-phone.mjs
```

The client registers a 3×5 deck, checks the default plugin image, waits for the
counter's title, presses key 0, and asserts that the title increments. Node 22+
provides the built-in WebSocket used by the test client.

For an automated test with two fresh engine processes, a temporary settings
file, and an automatically chosen loopback port:

```sh
cargo build --manifest-path engine/Cargo.toml
node engine/tools/test-counter.mjs
```

For the fingerprint-pinned TLS pairing/revocation proof, run
`DUODECK_TEST_MODULES=/tmp/duodeck-test node engine/tools/test-pairing.mjs`
after `npm install --prefix /tmp/duodeck-test ws`.

### v1.1 end-to-end scripts

Each starts its own engine on a free loopback port in a temporary data dir (`--insecure-dev`, no mDNS)
and needs only Node 22 and `cargo build` (macOS for the last three; they use the real Accessibility,
NSWorkspace and `open`, so run them outside a sandbox):

```sh
node engine/tools/test-pair-code.mjs              # pair.request / pair.confirm, limits, deny, QR still works
node engine/tools/test-apps.mjs                   # engine.apps with icons, cache, open-app by bundleId
node engine/tools/test-input.mjs                  # pointer/keyboard events (logged to a sink, nothing moves)
node engine/tools/test-input.mjs --real           # also moves the real cursor +40 px and back (needs Accessibility)
node engine/tools/test-connection-resilience.mjs  # rejected slots.show, plugin.install while connected, partial mode
```

`DUODECK_INPUT_SINK=<file>` makes the engine log resolved input events as JSON lines instead of posting
them. The shared helpers are in `tools/e2e-lib.mjs`.

The counter restart test explicitly opts into insecure transport and uses real
pairing; it keeps the fake phone token only in its isolated temporary directory.
This uses the installed official counter plugin and checks `0 → 1`, restarts
the engine, checks `1 → 2`, verifies settings on disk and the stable engine ID,
and cleans up both engines. It does not disturb an engine already on port 7878.
The separate `cargo test` suite covers WebSocket envelopes, geometry validation,
lifecycle ordering, state-specific renders, alerts, settings request IDs,
context/device isolation, corrupt settings, and bundle path containment.

Verified demo output:

```text
hello: engine 0.1.0
deck.snapshot: 15 keys, key 0 has plugin image
key.render: position=0 title=0
key.down + key.up: position=0
key.render: position=0 title=1
PASS: official counter incremented 0 -> 1
disk settings: count=1, stable engine ID
hello: engine 0.1.0
deck.snapshot: 15 keys, key 0 has plugin image
key.render: position=0 title=1
key.down + key.up: position=0
key.render: position=0 title=2
PASS: official counter incremented 1 -> 2
disk settings: count=2, stable engine ID
PASS: real plugin survives engine restart with persisted settings
```

Bonjour was also verified with `dns-sd -B _duodeck._tcp local.` and
`dns-sd -L '<instance name>' _duodeck._tcp local.` on macOS.

## Supported and missing SDK surface

Implemented:

- `registerPlugin`; `deviceDidConnect` / `deviceDidDisconnect`;
  `willAppear` / `willDisappear`; `keyDown` / `keyUp`.
- `setImage` (bundle file or data URL), `setTitle`, `setState`; manifest default
  images/titles and per-state overrides. Software-only targets are ignored.
- `showOk` / `showAlert` → phone `alert`.
- `setSettings` / `getSettings` → `didReceiveSettings`;
  `setGlobalSettings` / `getGlobalSettings` → `didReceiveGlobalSettings`,
  including optional SDK request IDs. Settings save after every write via
  temporary file and rename; instance identity uses device, slot and action,
  independent of transient SDK contexts.
- `logMessage` → stderr; Mac `openUrl` → default browser (HTTP/HTTPS only).
- All milestone 1 DuoDeck messages; request errors retain the request ID.

Limits and missing events/commands:

- Keys only (1–256 slots, at most 32 rows/columns); nonzero dials or a strip are
  rejected. No `dialDown`, `dialUp`, `dialRotate`, `touchTap`, feedback layouts,
  feedback updates, trigger descriptions, or Neo infobar support.
- No property inspector hosting/relay (`propertyInspectorDidAppear/Disappear`,
  `sendToPlugin`, `sendToPropertyInspector`), resource management, monitored
  application launch/termination, deep links, `systemDidWakeUp`,
  `titleParametersDidChange`, `deviceDidChange`, or `switchToProfile`.
  Re-registering geometry emits disappear/disconnect then connect/appear.
- M1 uses one static profile/page; M2 receives phone-owned slots. No engine
  profile editor, menu-bar/settings UI, pairing, TLS,
  native plugins, DRM, plugin installation API, or bundled Node runtime. No
  automatic restart of a crashed plugin. Logs report unsupported commands.
- Uses installed Node rather than selecting separate manifest-specific Node
  versions. SDK host info identifies a compatible Stream Deck 7.1 environment;
  it is not a claim of full SDK compatibility.
- M1 instance settings and plugin globals persist; M2 settings stay in memory.
  Transient images, titles and selected
  states are rebuilt on registration and can be restored by plugin `willAppear`.
- Settings and bundle images use synchronous disk I/O, and outgoing queues have
  no backpressure yet. This is a small LAN proof of concept, not a hardened
  multi-client runtime. macOS is verified; Windows/Android are not yet built.


## M2 relay verification

The phone supplies its visible buttons through `slots.show`; no engine profile
file is required for M2. See the protocol for capability discovery, slot-keyed
input/render/settings, macOS activity, and the six built-in computer actions.
Legacy M1 clients retain their profile and persisted instance settings.

```sh
cargo build --manifest-path engine/Cargo.toml
cargo test --manifest-path engine/Cargo.toml
cargo clippy --manifest-path engine/Cargo.toml --all-targets -- -D warnings
node engine/tools/test-counter-m2.mjs
node engine/tools/test-counter.mjs
```

The M2 script copies the installed real counter bundle to a temporary plugin
directory and uses an ephemeral loopback port. Override its source with
`DUODECK_COUNTER_BUNDLE=/path/to/com.duodeck.counter.sdPlugin`. It enables the
SDK's trace mode via Node's `--inspect-port=0` argument (without opening a
debugger listener), and confirms the actual plugin received `willDisappear`.
It checks count 5 → 6, `slot.settings`, `slot.render`, capabilities, activity,
phone-supplied settings on reappearance, and no per-button disk state. It removes
all temporary plugins/settings and stops the engine and plugin afterward.

M2 limitations: keys only; installed bundles are discovered at startup. No
native plugins, live plugin management, property inspectors, pairing/TLS, or
phone-side changes. Built-in app/link/Shortcut actions and actual
foreground-app handling of paste/hotkey/media still require interactive Mac
smoke testing. Program exit status and missing Accessibility permission are
reported to the phone; input injection cannot confirm app-level handling.
