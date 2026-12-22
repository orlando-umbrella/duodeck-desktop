# DuoDeck Desktop

[![CI](https://github.com/orlando-umbrella/duodeck-desktop/actions/workflows/engine.yml/badge.svg)](https://github.com/orlando-umbrella/duodeck-desktop/actions/workflows/engine.yml)

The Mac side of **DuoDeck**, a Stream Deck-style control surface where your phone is the deck. This repository is open source so you can read exactly what runs on your Mac.

- **Engine** (`engine/`, Rust): runs Elgato Stream Deck SDK plugins (Node.js or native executables, as each plugin's manifest declares) on your computer and serves the phone over your local network.
- **Menu-bar app** (`engine/desktop/`, Swift/AppKit): shows the pairing QR, lists paired phones, manages start-at-login, Accessibility and updates.
- **Packaging** (`engine/desktop/package.sh`, `appcast.sh`): builds the signed, notarized `DuoDeck.dmg` with the engine, Node and Sparkle inside.
- **Windows** (`windows/`, Rust): the tray app and the MSIX package. See [docs/DESKTOP-DISTRIBUTION.md](docs/DESKTOP-DISTRIBUTION.md#windows).
- **Catalogue** (`catalogue/`): the curated list of third-party plugins the phone can install.
- **Protocol** ([docs/PROTOCOL.md](docs/PROTOCOL.md)): the phone-to-engine API. Anyone can write a client.

The iPhone app is a separate, closed-source project. DuoDeck is not affiliated with Elgato; it implements the published Stream Deck plugin SDK ([docs](https://docs.elgato.com/streamdeck/sdk)) from scratch and contains no code from GPL projects.

## Trust and security model

You should not have to take our word for any of this; each claim points at the code or the protocol text.

**Pairing, two ways.** Both end with a long-lived token (244 random bits) that the engine stores only as a SHA-256 hash. Unpaired sockets can send only the pairing messages and `hello`, and are dropped after 15 seconds.

- *QR:* the menu-bar app shows a QR with the engine's address, the SHA-256 fingerprint of its certificate and a one-time code (244 bits, valid 120 seconds, consumed by the first successful claim).
- *Confirmation code:* a phone that found your Mac over Bonjour asks to pair. The Mac shows who is asking and a random 6-digit code **only in the menu-bar window**; you type it on the phone. The request lives 120 seconds, five wrong codes destroy it, and requests and wrong codes are rate-limited per source address.

The two ways do **not** give the same protection against someone on your network:

- QR pairing is certificate-pinned from the first byte (see TLS pinning below).
- Confirmation-code pairing binds the code to the certificate with a password-authenticated key exchange (CPace over ristretto255). The code never crosses the network. The phone and the Mac agree only if the phone used the code shown on the Mac **and** saw the Mac's own certificate, so a machine in the middle on your Wi-Fi cannot obtain the token even if you type the right code, and a recorded exchange cannot be used to try codes offline. Each attempt is one guess; five use up the request, and 20 wrong guesses in 10 minutes from anywhere on the network pause pairing by code until you allow it again in the menu-bar window. The token is released only after both sides prove they hold the same key, sealed under that key.

See [Pairing and devices](docs/PROTOCOL.md#pairing-and-devices) and [Pairing by confirmation code](docs/PROTOCOL.md#pairing-by-confirmation-code).

**TLS pinning.** The engine creates a self-signed certificate once and keeps it. A phone paired by QR verifies the certificate's fingerprint from the QR **before sending any bytes**, so a rogue host on your Wi-Fi cannot impersonate your Mac, and normal CA validation is not relied on. After pairing, the phone keeps that pin. A phone paired by confirmation code pins the certificate the exchange was bound to. Plain WS/HTTP exists only behind the `--insecure-dev` flag, which the packaged app never passes. Authentication is mandatory either way.

**Revocation.** In the app (or from any paired phone) you can remove a phone. Its token stops working, its live connections close and queued input is refused. Pairing, claims and revocations are written to `security.log` without codes or tokens.

**What the engine can do on your Mac.** It is not sandboxed, because posting keyboard input and running plugins require it. A paired phone can:

- press buttons that run installed plugin actions;
- act as a trackpad and keyboard: move the pointer, click, scroll, type text and send key combinations (`pointer.*` and `key.*` in the protocol). These need the Accessibility permission and are ignored without it;
- use built-in actions: open an http(s) link, open an app by bundle id (chosen from the installed-apps list), run an Apple Shortcut by name, paste text, send a hotkey, send a media key, three dials (system volume, screen brightness, media scrub) and live tiles (CPU, memory, disk, battery, network and the current Music or Spotify track); dials and tiles are sampled only while a phone shows them. These use fixed executables and argument arrays, never a shell. Paste, hotkey and media need the macOS **Accessibility** permission, which you grant yourself in System Settings;
- list the apps installed on the Mac (names and icons) so you can pick one to open;
- install, update and remove plugins from the [catalogue](catalogue/).

A paired phone is therefore trusted like a keyboard and mouse on your Mac: pair only phones you own, and remove ones you no longer use.

**Plugins run with your user permissions.** A Stream Deck plugin is arbitrary code: Node.js, or a native executable for plugins that ship one. The engine starts each one with a small environment allow-list (so your shell's exported keys and passwords are not inherited), a loopback-only plugin socket and a per-plugin registration token. Only install plugins you trust. Catalogue downloads are checked against a pinned SHA-256, extraction is capped in size and entry count, and paths are contained to the plugin's folder.

**Network exposure.** The phone API listens on port 7878 on your local network (change it with `--listen`) and advertises itself over Bonjour as `_duodeck._tcp`. The control channel the menu-bar app uses is on a separate loopback-only port behind a random bearer secret in a `0600` file; it is never routed on the LAN. Identity and pairing files live in `~/Library/Application Support/DuoDeck` with mode `0700`/`0600`.

**Outbound traffic.** The engine makes requests only to fetch the plugin catalogue (signed, refreshed every 15 minutes, with a copy embedded; `--catalogue` can point elsewhere), to fetch the plugin icons the catalogue lists (PNG files from `raw.githubusercontent.com`, requested when the catalogue is opened) and to download plugins you ask to install. The menu-bar app looks for updates on GitHub while it runs and installs them through Sparkle; with automatic updates off, it checks once a day and asks first. There is no analytics or telemetry code in this repository.

**Updates.** Releases are signed with a Developer ID and notarized by Apple. The app updates itself with [Sparkle 2](https://sparkle-project.org): the app embeds an EdDSA public key and only installs update archives signed by the matching private key (held by the maintainers, never in this repository). Details and the release pipeline: [docs/DESKTOP-DISTRIBUTION.md](docs/DESKTOP-DISTRIBUTION.md).

Found a problem? See [SECURITY.md](SECURITY.md).

## Install

Download `DuoDeck.dmg` from the Releases page, drag **DuoDeck** to Applications and open it. The first run registers the engine as a login item and shows the pairing QR; macOS will ask for Local Network access and, for keyboard actions, Accessibility.

## Build and run from source

Requirements: macOS 14+, Xcode command line tools, [Rust](https://rustup.rs) stable, Node.js 24+ on `PATH` (for JS plugins in dev builds).

```sh
cargo test --manifest-path engine/Cargo.toml          # engine tests (also run on Linux in CI)
./engine/desktop/build.sh                             # dev build: engine/target/DuoDeck.app, ad-hoc signed
open engine/target/DuoDeck.app                        # pair a phone from the window
```

Run the engine alone with the example counter plugin and profile:

```sh
(cd engine/examples/counter && npm ci && npm run build)
mkdir -p "$HOME/Library/Application Support/DuoDeck/Plugins"
cp -R engine/examples/counter/com.duodeck.counter.sdPlugin "$HOME/Library/Application Support/DuoDeck/Plugins/"
cargo run --manifest-path engine/Cargo.toml -- --profile engine/examples/profile.json
```

More: [engine/README.md](engine/README.md) (options, plugin install, test harnesses) and [engine/desktop/README.md](engine/desktop/README.md) (the menu-bar app).

To build the distributable dmg yourself: `engine/desktop/package.sh --version X.Y.Z --build N`. It is ad-hoc signed and has automatic updates off; add `--sign developer-id --public-key <Sparkle EdDSA public key>` to sign with your own Developer ID. Your build will not be able to update to or from official releases, because it will not carry the project's signing keys.

## Layout

| Path | What |
|---|---|
| `engine/` | Rust engine, tests, tools and the example counter plugin |
| `engine/desktop/` | Swift menu-bar app, packaging scripts, Sparkle appcast tooling |
| `catalogue/` | Plugin catalogue (`catalogue.json`, `schema.json`, icon tooling) |
| `docs/PROTOCOL.md` | Phone-to-engine API |
| `docs/DESKTOP-DISTRIBUTION.md` | Packaging, signing, notarization, updates |

## Contributing and licence

See [CONTRIBUTING.md](CONTRIBUTING.md). Licensed under the [Apache License 2.0](LICENSE); third-party notices and the trademark note are in [NOTICE](NOTICE).
