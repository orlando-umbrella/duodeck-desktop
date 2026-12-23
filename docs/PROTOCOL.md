# DuoDeck API (v0, draft)

The phone talks to the engine over one WebSocket. JSON text frames; key images may also go as binary frames later (if base64 turns out to be too slow).

## Transport

- Discovery: Bonjour service `_duodeck._tcp`, TXT record `v=0`, `name=<computer name>`, `id=<engine id>`, `fp=<certificate sha256>` (the same lowercase hex digest as the QR's `fp`; added so a phone can pin the certificate for confirmation-code pairing; older engines omit it).
- The phone API is `wss://<host>:<port>/v0`. Plugin settings pages use HTTPS on the same port. Plain WS/HTTP is available **only** with `--insecure-dev`; authentication is still required. The plugin SDK listener stays on loopback with its existing registration contract.
- The engine generates a self-signed certificate once. Its private identity and hashed device records live in `~/Library/Application Support/DuoDeck` (override security storage with `--data-dir DIR`), with directory mode 0700 and file mode 0600. Restarting and updating preserve the certificate and tokens; deleting the identity requires re-pairing. An identity or device list that exists but cannot be read or parsed stops the engine with an error in its log; it is never replaced. Do not silently trust a changed certificate.
- The desktop QR holds `duodeck://pair?host=…&port=…&fp=<cert sha256>&code=<one-time code>`. Query values are URL encoded; `fp` is the lowercase 64-character SHA-256 hex digest of the **DER leaf certificate**. Pin and verify this fingerprint before sending any application bytes, including `pair.claim`; normal public-CA/hostname validation does not establish trust for this self-signed identity. HTTPS inspector loads and their WSS bridge must use the same pin. Never replace this with globally disabled certificate verification.
- Discovery locates engines; it does not authenticate them, and the TXT `fp` is as unauthenticated as the rest of the record. QR pairing pins the certificate from the QR before any bytes are sent. Confirmation-code pairing (below) binds the 6-digit code to the certificate the phone actually saw with a password-authenticated key exchange (CPace, see [Binding the code to the certificate](#binding-the-code-to-the-certificate)): a machine-in-the-middle presenting its own certificate cannot complete it, even if the person types the right code, and cannot test codes offline. The QR host defaults to the local outbound LAN address; use `--pair-host HOST` for a specific reachable LAN hostname/address on multihomed Macs.

### Pairing and devices

| Type | Payload / result |
|---|---|
| `pair.claim` | `{ "code": "…", "deviceId": "stable-uuid", "deviceName": "Alex’s iPhone" }` → `{ "token": "…", "deviceId": "…" }` |
| `hello` | Existing fields plus required `token`; succeeds only when that token belongs to `deviceId`. Claiming does not implicitly authenticate; send `hello` next. |
| `device.list` | Authenticated request `{}` → `{ "devices": [ { "deviceId": "…", "deviceName": "…", "pairedAt": 1797140000 } ] }` (Unix seconds; no token or hash). |
| `device.revoke` | Authenticated request `{ "deviceId": "…" }` → `{ "removed": true }`; any paired phone may remove a phone, including itself. |

The desktop creates a cryptographically random one-time code with a 120-second
TTL. Minting a new code invalidates the old one. Codes and long-lived tokens each
contain 244 random bits. Codes are stored only as hashes in memory; only the
SHA-256 hash of each device token is persisted. A successful claim consumes the
code atomically with saving the device. A valid code for a device ID that is
already paired replaces that pairing (a new token; the old token and its live
sessions stop working), so a phone that chose "Forget" can pair again. IDs and names are 1–128 UTF-8
bytes. Tokens have no automatic expiry; removal is the revocation mechanism.

### Pairing by confirmation code

A phone that found the computer over Bonjour has no QR to scan. It asks to pair, the Mac shows who is
asking and a 6-digit code, the person types the code on the phone:

| Type | Payload / result |
|---|---|
| `pair.request` | `{ "deviceName": "Alex’s iPhone Duo", "deviceId": "stable-uuid" }` → `{ "requestId": "…", "expiresIn": 120, "digits": 6 }`. The code is **not** in the reply. `deviceId` is optional but should be sent: the code is then bound to that device. |
| `pair.confirm` | `{ "requestId": "…", "deviceId": "stable-uuid", "deviceName": "…", "cpace": { "ya": "<base64>" } }` → `{ "cpace": { "yb": "<base64>", "tag": "<base64>" } }`. The phone's CPace share; the code itself never travels. `deviceName` is the exchange's associated data, so it is authenticated. Nothing secret is returned yet. |
| `pair.finish` | `{ "requestId": "…", "deviceId": "…", "cpace": { "tag": "<base64>" } }` → `{ "deviceId": "…", "cpace": { "token": "<base64>" } }`. Sent only after the phone verified the engine's `tag`. The token is the same long-lived token `pair.claim` returns, sealed under a key from the exchange. Send `hello` next. |
| `pair.cancel` | `{ "requestId": "…" }` → `{ "cancelled": true }`. The phone gives up; the Mac can also deny. |

All four are accepted before authentication and fail with these `error.code` values (the socket stays
open): `wrong_code`, `pairing_expired` (no such request, it expired, was denied, was used, or burned by
too many wrong codes), `rate_limited`, `pairing_paused` (see below), `invalid_request` (also a
`pair.confirm` with a bare `code`: the unbound exchange is gone, and because a code sent in clear may have
reached a relay, that request is destroyed too). A wrong code shows up on the phone, not the engine: the
engine's `tag` does not verify, and the phone sends no `pair.finish`. `wrong_code` is what a `pair.finish`
whose tag does not verify gets.

- The code is 6 uniformly random digits, generated by the engine, kept in memory only, never logged. It
  is shown on the Mac only: the settings window reads it from the loopback control socket (`status` →
  `pending`: `[{ requestId, deviceName, code, address, expiresIn }]`; `pair.cancel` with `requestId`
  denies it). The settings window brings itself forward when a request arrives.
- A request lives 120 seconds. One request per phone: asking again replaces the earlier one. At most 4
  are pending, the oldest is dropped. Device names are stripped of control characters.
- **5 exchanges spend the request**: each `pair.confirm` is one guess at the code and counts as soon as it
  arrives, so after five the request is gone even if the sixth would have been right. Each exchange takes
  one `pair.finish` tag; a wrong one burns it. Per source address: at most 5 `pair.request` per minute and
  10 guesses per minute (`rate_limited`); a guess that turns out right is not counted. The limits are
  per address, so a flood from one phone cannot lock the user's phone out.
- **Global cap:** 20 wrong guesses within 10 minutes, from any mix of addresses, pause code pairing. Every
  pending request is dropped and `pair.request` / `pair.confirm` / `pair.finish` fail with `pairing_paused`
  until the person resumes it in the Mac window (control command `pair.resume`; `status` reports
  `codePairingPaused`, and the window comes forward). Without it an attacker rotating source addresses
  could guess at about 10 per address per minute. QR pairing is not affected.
- Confirming replaces an earlier pairing of the same `deviceId`, like a valid QR code does. The QR flow
  (`pair.claim`) is unchanged and keeps working next to it.
- Audit log events: `pair.requested`, `pair.request.rate_limited`, `pair.confirm.started`,
  `pair.confirm.accepted`, `pair.confirm.refused`, `pair.confirm.rate_limited`, `pair.code.paused`,
  `pair.code.resumed`; no codes, tokens or names.

#### Binding the code to the certificate

CPace ([draft-irtf-cfrg-cpace-21](https://datatracker.ietf.org/doc/draft-irtf-cfrg-cpace/)), cipher suite
CPACE-RISTR255-SHA512, initiator-responder mode. The phone is the initiator A, the engine the responder B.
A keyed hash of the code over the fingerprint would not do: a 6-digit code has a million values, so anyone
who recorded one exchange could try them all offline. With CPace each exchange tests exactly one guess,
online, and the recorded messages are useless without a secret scalar.

- The phone records `fp_seen`, the SHA-256 of the DER leaf certificate its TLS connection presented (a phone
  that pins the TXT `fp` has `fp_seen` = that pin). The engine uses its own, `fp_own`.
- `PRS` = the 6 code digits as ASCII. `sid` = the UTF-8 bytes of `requestId` (fresh, random, from the engine).
  `CI` = `lv_cat("DuoDeck pair v2", fp, deviceId)`, with `fp` the 32 raw digest bytes (`fp_seen` on the phone,
  `fp_own` on the engine) and `deviceId` UTF-8. `ADa` = the UTF-8 `deviceName` exactly as sent in
  `pair.confirm` (empty if absent); `ADb` = empty.
- As in the draft: `g = calculate_generator(SHA-512, PRS, CI, sid)`; scalars are 32 random bytes with the top
  four bits cleared; `Ya = ya·g`, `Yb = yb·g` (32-byte ristretto255 encodings); `K = yb·Ya = ya·Yb`, abort on
  an invalid encoding or the neutral element; `ISK = SHA-512(lv_cat("CPaceRistretto255_ISK", sid, K) ||
  lv_cat(Ya, ADa) || lv_cat(Yb, ADb))`.
- Key confirmation as in draft section 10.4, with one deliberate deviation: `mac_key =
  SHA-512("CPaceMac" || sid || ISK)[0..32]`, the first 32 bytes rather than all 64, because that is the
  key length libsodium's HMAC-SHA512 takes (a uniform 256-bit key loses no strength).
  `tag_B = HMAC-SHA512(mac_key, lv_cat(Yb, ADb))` (in the `pair.confirm` reply),
  `tag_A = HMAC-SHA512(mac_key, lv_cat(Ya, ADa))` (in `pair.finish`). Both sides compare in constant time.
- Token: `token_key = SHA-512("DuoDeckToken" || sid || ISK)[0..32]`; `cpace.token` is
  ChaCha20-Poly1305 (RFC 8439) of the UTF-8 token, all-zero nonce (the key is used once), associated data
  `deviceId`, ciphertext followed by the 16-byte tag.
- Base64 is standard with padding. [`cpace-test-vectors.json`](cpace-test-vectors.json) holds one full exchange
  (fixed scalars) that every implementation must reproduce; the draft's appendix B.3 vectors check the
  primitives.

The same code with another certificate (a relay), or another code with the right certificate, gives
different keys: the phone rejects `tag_B` and sends nothing more, and the engine issues nothing. Changing
any of the above means a new label (v1 had empty `ADa`; v2 authenticates `deviceName`).
Implementations wipe scalars, `K`, `ISK` and derived keys once they are no longer needed.

Only `pair.claim`, `pair.request`, `pair.confirm`, `pair.finish`, `pair.cancel` and `hello` are accepted before authentication. All other
requests/events (including plugin installs and inspector URL minting) are
refused and the socket closes; bad/missing/revoked hello tokens return
`unauthorized` and close. Pair claim failures return `invalid_request` and leave
the socket available for retry. Unauthenticated sockets time out after 15 seconds.
The QR flow (`pair.claim`) has no claim attempt limiter: codes carry 244 random bits and live 120 seconds, and a
global limiter would let any LAN host lock the Mac's user out of pairing.

The newest authenticated session for a `deviceId` wins. When a second session sends
`deck.register` or `slots.show` for a device that already has a deck, the engine
removes the old deck and closes the old socket (a phone that left Wi-Fi without a
FIN would otherwise hold the deck until the engine wrote to its dead socket). The
engine also closes a phone socket that sends nothing, not even a WebSocket ping,
for 45 seconds; phones ping every 15 seconds. Phone messages may be up to
4 MiB once authenticated (plugin settings can hold images); before
authentication they are capped at 64 KiB.

Revocation persists before acknowledgment, removes live slots/inspector
capabilities, and closes all live phone sockets for that device. Queued future
input is refused. Already launched actions/downloads are not undone. A phone
revoking itself may receive the close before its response. Pair creation,
accepted/refused claims, and revocation are logged to `security.log`
without codes, tokens, or caller-provided names.

The native macOS menu-bar settings app uses a separate random loopback port and
an Authorization bearer secret in private `control.json`. Its `/control` POST
commands (`status`, `pair`, `pair.cancel`, `pair.resume`, `revoke`, `ring`, `quit`) are never routed on the LAN listener and
require this secret; pairing codes cannot be minted by unauthenticated phones.
The endpoint opens before the engine has loaded: until then `status` answers `starting: true` and every other
command waits. `accessibilityRestart: true` in `status` means macOS has granted Accessibility but this engine process
does not see it until it restarts. `activity` in `status` (`idleSeconds` since the last phone press, dial, dragged level,
pointer or key input, `held`, `pluginInstall`) tells the app when it can install an update. `quit` stops the engine cleanly (it reaps its plugins and removes the control file); the Windows tray app uses it because Windows has no SIGTERM to send. The control file (`url`, `secret`, `pid`) is removed on normal shutdown. This trusts the local OS user,
who already owns the engine’s identity files.

## Envelope

```jsonc
// request (phone -> engine)
{ "id": 7, "type": "profile.list", "params": { } }
// response (engine -> phone)
{ "id": 7, "ok": true, "result": { } }
{ "id": 7, "ok": false, "error": { "code": "not_found", "message": "…" } }
// event (engine -> phone, no id)
{ "type": "key.render", "data": { } }
```

## Profile surface (engine-owned profile)

The original surface: the engine owns a hand-written profile and the phone registers its geometry. New clients should use the [slot relay](#slot-relay-phone-owned-profiles) instead.

| Type | Direction | Payload |
|---|---|---|
| `hello` | phone → engine (request) | `{ "app": "duodeck-ios", "version": "0.1.0", "deviceId": "<stable uuid>", "deviceName": "Alex's iPhone Duo", "token": "<paired token>" }` → `{ "engine": "0.1.0", "engineId": "…", "computerName": "…" }` |
| `deck.register` | request | `{ "geometry": { "rows": 4, "columns": 6, "dials": 0, "strip": false }, "posture": "folded" \| "flat" }` (iPhone Duo: folded = one 3x4 panel, `rows` 4 `columns` 3; unfolded = two panels side by side, 4 x 6; positions are row-major over all columns, so the right panel starts at column 3) → `{ "deviceId": "…", "profile": "Default", "page": 0 }`. Sent again when the phone folds or rotates. |
| `deck.snapshot` | event | Every visible slot: `{ "keys": [ { "position": 0, "image": "data:image/png;base64,…", "title": "…", "titleStyle": { … } } ], "dials": [ … ] }`. Sent after `deck.register` and after profile/page switches. |
| `key.render` | event | One key changed: `{ "position": 4, "image": "data:…" \| null, "title": "…" \| null }` |
| `key.down` / `key.up` | phone → engine (event, no reply) | `{ "position": 4 }` |
| `alert` | event | `{ "position": 4, "kind": "ok" \| "error" }` (plugin `showOk` / `showAlert`; phone flashes the key) |

Positions are row-major, starting at 0 top-left, like the Elgato SDK's `coordinates`.

`key.render` fields are independent: a field that is absent keeps its current value, an explicit `null` clears it (the phone then shows the empty key or no title). The phone ignores unknown fields and unknown event types.

## Slot relay (phone-owned profiles)

The phone owns profiles, pages and button settings. After `hello`, a client
selects the relay path by sending its first successful `slots.show`. It may do
this directly, without `deck.register` or an engine profile file. Clients of the
profile surface retain `deck.register`, the hand-written profile, `deck.snapshot`,
`key.render`, position input, and legacy persisted instance settings. Both kinds
of phone can connect to the same engine. Once a session has selected the slot
relay, `deck.register` is rejected; change geometry through `slots.show` instead.

| Type | Direction | Payload |
|---|---|---|
| `slots.show` | request | `{ "slots": [ { "slotId": "button-uuid", "position": 0, "controller": "Keypad", "action": "com.duodeck.counter.increment", "settings": { "count": 5 }, "state": 0, "rev": 2 } ], "geometry": { "rows": 3, "columns": 5, "dials": 0, "strip": false } }` → `{ "slots": 1 }` |
| `slot.down` / `slot.up` | phone → engine event | `{ "slotId": "button-uuid" }` in `data`. Executes a built-in on down, or forwards `keyDown` / `keyUp` to its plugin. Position-based `key.down/up` also remain accepted. |
| `slot.level` | request | `{ "slotId": "button-uuid", "level": 0.62 }` → `{}`. Sets the level of a visible `volume` or `brightness` **key** outright, 0–1 (a number outside is clamped; anything else is refused, and so is a slot with no level to set). Setting the volume unmutes. Accepted means queued, not written: a newer level replaces one still waiting for the Mac and the last one is always written, so a fast drag cannot pile up. The slot's live `value` ([below](#live-tile-values)) reports where the Mac ended up. An engine that has it says which actions take it in `engine.info`: `"slotLevel": { "actions": [ "com.duodeck.computer.volume", "com.duodeck.computer.brightness" ] }`; without it the phone keeps those keys as plain presses. |
| `slot.settings` | event | `{ "slotId": "button-uuid", "settings": { "count": 6 } }`. Exact replacement settings from plugin `setSettings`, never a merge. The phone must save them. `rev` counts the engine's settings writes for the slot; the phone echoes the last one it saw in `slots.show`, and the engine ignores the settings of an echo older than its own revision, so two quick plugin writes cannot roll back. |
| `slot.render` | event | `{ "slotId": "button-uuid", "image": "data:…" | null, "title": "6" | null, "state": 0, "titleStyle": { … } }`. Full current visual, including the selected state; sent after the `slots.show` response and on plugin changes. Null clears a visual. |
| `alert` | event (slot relay) | `{ "slotId": "button-uuid", "kind": "ok" | "error", "message": "optional diagnostic" }`. Plugin alerts and built-in completion/failure. Alerts on the profile surface keep `position`. |
| `ring` | event (any connected phone) | `{ "from": "computer name" }`. The computer asks the phone to make itself found: a loud sound, a vibration and a notification. Sent to every connected phone by the control command `ring` (`{ "rung": 2 }` says how many were reached); a menu-bar or tray item can call it. A phone that does not know `ring` ignores it. |
| `engine.info` | request | `{}` → capability object below. Requires `hello`; does not switch a deck to the slot relay. |
| `engine.changed` | event | Full capability object in `data`, when the connected-plugin status or Accessibility permission changes. |
| `engine.activity` | event | `{ "lastInputAt": 1797140000000 }`: Unix epoch milliseconds of the last physical keyboard/mouse input on this Mac, from CoreGraphics HID-system idle time. |

`slots.show` takes an optional `"partial": true` (see "Rejected `slots.show`" below).
`slots.show` replaces the entire visible set; send an empty array to hide all
buttons. Every slot field is required. `slotId` is 1–128 UTF-8 bytes, unique
across all visible slots on this engine, and is used unchanged as the Elgato
`context`. Positions must be unique within each controller (a key and an encoder can both
use position 0) and inside the corresponding geometry. Geometry is
optional: retain the preceding geometry, or use 16×16 if this is the first
registration. Send actual geometry on connect and fold so plugin coordinates
match the phone. Limits are 1–256 keys, at most 32 rows/columns, and 0–32 dials. `strip: true`
requires at least one dial. Slots accept `Keypad` or `Encoder`; the installed
action must support that controller and its state index must exist. An invalid replacement returns `invalid_request`
without changing any live slots. Unknown/session-mismatched slot input is
rejected (event errors are logged; requests with an `id` get an error response).

Added, moved, replaced, or geometry-affected slots receive `willDisappear` for
the old placement and `willAppear` for the new placement. An unchanged slot
keeps its context and rendered visuals, with no lifecycle churn. A settings edit
on a retained slot sends `didReceiveSettings`; its selected state follows the
phone's `state`. New and reconnecting plugins receive `willAppear` with the
latest in-memory settings. Disconnecting the phone hides all its slots.

In the slot relay, `setSettings` updates the engine's in-memory copy immediately (including
subsequent key events and `getSettings`) and emits `slot.settings`. No slot-relay button
settings are written to disk. On reappearance/reconnect the phone supplies the
saved settings again. Plugin-wide `setGlobalSettings` / `getGlobalSettings`
continue using computer-local persistent storage. Instance persistence of the profile surface stays
only for compatibility and does not apply to relay slots.

### Capabilities and activity

Example `engine.info` result (icons may be embedded data URLs or null):

```json
{
  "os": "macos",
  "computerName": "Alex's Mac",   // the name from System Settings > General > About, not the network hostname
  "plugins": [
    {
      "id": "com.duodeck.counter", "name": "Counter", "version": "0.1.0.0", "connected": true,
      "icon": "data:image/png;base64,…",
      "actions": [ { "uuid": "com.duodeck.counter.increment", "name": "Counter", "icon": "data:image/png;base64,…", "keyImage": "data:image/png;base64,…", "controllers": ["Keypad"] } ]
    },
    {
      "id": "com.duodeck.computer", "version": "0.1.0", "builtin": true,
      "actions": [ { "uuid": "com.duodeck.computer.hotkey", "name": "Hotkey", "icon": null, "controllers": ["Keypad"], "available": true, "requiresAccessibility": true, "sensitive": false } ]
    }
  ],
  "builtins": [ { "uuid": "com.duodeck.computer.hotkey", "name": "Hotkey", "icon": null, "controllers": ["Keypad"], "available": true, "requiresAccessibility": true, "sensitive": false } ],
  "permissions": { "accessibility": true, "screenRecording": true },
  "screen": { "version": 1, "codecs": ["h264"], "maxWidth": 1920, "maxHeight": 1200, "maxFps": 30 }
}
```

**Descriptions.** Every action has `description`, one plain sentence saying what pressing it does, shown under its
name in the phone's picker. A plugin action's is its manifest `Tooltip`, else the plugin's `Description` (`null` if
neither); a built-in's is in `engine/src/builtins/descriptions.txt`, and a test fails for a built-in without one.

**Icons.** Every plugin has `icon` (its manifest `Icon`, else its first action's icon) and every
action has `icon` (manifest `Actions[].Icon`, else the key image) and `keyImage` (the first
`States[].Image`, the default look of the key), all PNG data URLs or `null`. The `@2x` file wins over the 1x
file; a manifest that only ships SVG/JPEG/GIF gets that file under its own MIME type; an image over
256 KiB is left out. Paths stay inside the plugin bundle. Built-in computer actions have `null` icons:
the phone draws its own. The same fields are in `plugin.list`. Images are read once per installed
plugin and cached, not on every `engine.info`.

**Updates.** `autoUpdate` is the Mac app's "Update automatically" choice (`null` until the app has
reported it, for example an engine run from a terminal). `update` is the signed catalogue's update push
(all `null`/`false` without one):

```json
"autoUpdate": false,
"update": { "desktopVersion": "0.1.3", "latest": "0.1.5", "minimum": "0.1.4", "urgent": false,
            "available": true, "desktopBelowMinimum": true, "appMinimumBuild": 1010 }
```

`available`: the Mac app is older than `latest` (it updates itself). `desktopBelowMinimum`: older than
`minimum`; the phone shows "Update DuoDeck on your Mac". `appMinimumBuild`: a phone whose build is lower
shows a gentle "Update DuoDeck" note (App Store / TestFlight); the phone cannot update itself. Release
numbers compare numerically (`0.1.9` < `0.1.10`). The values come from the catalogue's `engine` and `app`
blocks (`catalogue/schema.json`) and only from the signed catalogue, never from a developer override.

**Sensitive actions.** A built-in action descriptor carries `sensitive` (boolean, `false` when absent): the action
ends the user's session or is otherwise worth a second look, so a phone should ask for Face ID, a passcode or an explicit
confirmation before sending its press. Today only Lock or sleep screen is sensitive. The flag is advice for the client;
the engine runs the action the same way either way.

`engineVersion` is the release number the engine was packaged as (`package.sh --version`, the same as
the Mac app's version; a development build reports Cargo's version). `hello` returns the same string as
`engine`.

**`update.check`** (request, paired phones only, after `hello`): `{}` →
`{ "current": "0.1.3", "latest": "0.1.5" | null, "checking": true, "updating": true }`. It asks the Mac's
menu-bar app to run an update check now instead of waiting for the next scheduled one; the app picks the request up
on its next status poll (about 2 s). `current` is the Mac app's version (the engine's when no app has
reported), `latest` the signed catalogue's `engine.latest` (`null` without one). `checking`: the app is
running and took the request (`false` for an engine run without the app: nothing happens). `updating`:
it will also install without asking — automatic updates are on and a newer release is listed or none is
known yet; the app relaunches with the new version and the phone reconnects. With automatic updates off
the check still runs and the update is offered on the Mac for the person to accept. Repeated requests
before the app's next poll make one check. The phone shows "Update now" for a request whose button needs
a newer engine.

`builtins` contains every built-in action descriptor (sixteen); the same descriptors
are also under the built-in plugin in `plugins`. `os` is `macos` on Mac
(`windows` / `linux` on those build targets; computer actions are currently
available only on macOS). Bundles installed from outside the engine are discovered at engine startup; plugins installed, updated or removed through the
[plugin management surface](#plugin-management-surface) take effect immediately. `connected` refers to the current
plugin WebSocket, not whether the bundle is installed.

Clients subscribe to capability changes and activity by requesting `engine.info`
or successfully sending `slots.show`. Clients of the profile surface only receive no new engine
events. Polling is once per second, so events are throttled to at most one of
each type per second. The first activity sample is sent even if idle; subsequent
samples require the estimated input timestamp to change by at least 250 ms.
An unavailable idle-time reading produces no activity event. `engine.changed`
contains a complete fresh capability object, not a patch. There is no initial
`engine.changed`; use `engine.info` for the initial snapshot.

### Built-in computer actions

Use these UUIDs in `slots.show` just like installed plugin actions, with
`controller: "Keypad"` and `state: 0`. All execute once on key down; completion
emits a slot-keyed `alert`. They accept these settings:

| Action UUID suffix under `com.duodeck.computer.` | Settings | Behavior |
|---|---|---|
| `open-link` | `{ "url": "https://example.com" }` | Open an HTTP/HTTPS link in the default browser. Other schemes are rejected. |
| `open-app` | `{ "bundleId": "com.apple.calculator" }` or `{ "app": "Calculator" }` | `bundleId` (from `engine.apps`) runs `open -b`; it must look like `com.example.App` (letters, digits, `.`, `-`, `_`). The older `app` form is `open -a` with an installed app name or path. `bundleId` wins when both are set. On Windows `bundleId` is a Start menu AppID from `engine.apps` (letters, digits and `. - _ ! { } \ : ( ) , + ' space`) and is started through `explorer.exe shell:AppsFolder\<id>`; the `app` form is the full path of a `.exe` or `.lnk` on a local drive (`C:\Tools\a.exe`; `%VAR%` is expanded), started through `explorer.exe` with no shell and no arguments. A network path (`\\server\share`), a relative path, `..`, or any other file type is refused; documents go to `open-file`. |
| `shortcut` | `{ "name": "My Shortcut" }` | `shortcuts run` by name. |
| `append-line` | `{ "path": "~/Notes/log.md", "text": "Idea" }` | Quick note: appends `- 2026-12-22 14:03Z Idea` (UTC) to the file, creating it if missing. `path` must be a full path (or start with `~/`) to a `.md` or `.txt` file; anything else is refused. macOS and Windows. |
| `paste` | `{ "text": "Hello" }` | Replace the clipboard with UTF-8 text and send Command-V to the foreground app. The clipboard remains replaced. |
| `hotkey` | `{ "keyCode": 9, "modifiers": ["command"] }` | macOS virtual key code 0–127 (on Windows the engine translates it to the same physical key); optional modifier array accepts `command`, `shift`, `option`, `control`; on Windows `command` is Ctrl, `option` is Alt, and `windows` is the Windows key. The declared form (`engine.info`) labels keys and modifiers with the computer's own names. Posts both down and up. |
| `media` | `{ "command": "playPause" }` | System media key; command is `playPause`, `next`, or `previous`. |
| `volume` | none | Sits on both controllers: also a key. Key down toggles mute of the default output device; `slot.level` sets its volume. Keys saved before `slot.level` may carry `{ "mode": "mute" }` (the same), `"up"` or `"down"` (each press steps the volume by 5 %, and turning up from muted unmutes); these keep working, and unknown mode values are refused. While shown, the key's face carries a live `volume` value (`muted`, `percent`, [below](#live-tile-values)); key down needs no Accessibility permission. |
| `brightness` | none | Also on both controllers: `slot.level` sets the **built-in** display's brightness. Key down steps it by 6.25 %, like the macOS brightness keys, for phones and keys from before `slot.level`: up, or down with `{ "mode": "down" }`; unknown mode values are refused. A phone that draws the key as a slider or knob sends no key down. While shown, the key's face carries a live `brightness` value (`percent`, [below](#live-tile-values)); key down needs no Accessibility permission. |
| `speak` | `{ "text": "Dinner is ready" }` | Speaks up to 1000 characters through the computer's speakers (`say` on macOS, the .NET speech synthesizer on Windows). |
| `play-sound` | `{ "path": "/Users/me/ding.mp3" }` | Plays a file already on the computer; the path must be absolute. macOS plays WAV, MP3, M4A, AIFF and CAF; Windows plays WAV. |
| `fade-volume` | `{ "percent": 0, "seconds": 5 }` | Moves the system volume to `percent` (0–100) over `seconds` (1–60). An output with no volume control is refused. |
| `mic-mute` | none | Toggles the default microphone. macOS sets its input volume to 0 and restores the level it had; Windows flips the capture device's mute. |
| `next-output`, `next-input` | none | macOS only. Make the next sound output (or microphone) the default, wrapping round; one device is refused. |
| `music-playlist` | `{ "playlist": "Focus" }` | macOS only. Plays an Apple Music playlist by name (Automation permission for Music). |
| `skip` | `{ "seconds": 15 }` | Jumps the playing track by `seconds` (-300 to 300, not 0). macOS scripts Music and Spotify; Windows uses the system media session, so any player in the volume flyout works. |
| `screenshot` | `{ "area": "full", "to": "file" }` | `area` is `full` or `select` (macOS only, you pick the area); `to` is `file` (`DuoDeck-<time>.png` in Pictures) or `clipboard`. macOS needs Screen Recording permission. |
| `screen-recording` | none | macOS: the first press starts recording to `DuoDeck-<time>.mov` in Pictures (up to an hour), the next one stops it (Screen Recording permission). Windows: presses Win+Alt+R, the Xbox Game Bar's record toggle (Game Bar on; the clip lands in Videos\Captures). |
| `webcam-photo` | none | Takes a photo with the computer's camera into Pictures (`DuoDeck-<time>.png` on macOS, `.jpg` on Windows). |
| `webcam-video`, `audio-recording` | none | First press starts, the next stops. Video goes to Pictures (`.mov` on macOS, `.mp4` on Windows), audio to Music (`.m4a`). macOS asks for Camera or Microphone permission on first use; the camera video has no sound. |
| `audio-level` | none | A live `level` tile (percent on a decibel scale, -60 dB is 0). Windows: what the speakers play, no permission. macOS: the microphone, listened to for 120 ms per reading (Microphone permission). |
| `color-picker` | none | Copies the colour of the pixel under the pointer as `#RRGGBB`. macOS needs Screen Recording permission. |
| `cpu` | none | Live tile ([below](#live-tile-values)). Key down does nothing (an `ok` alert). |
| `memory`, `disk`, `battery`, `network` | none | Live tiles ([below](#live-tile-values)). Key down does nothing (an `ok` alert). |
| `now-playing` | none | Live tile ([below](#live-tile-values)). Key down plays or pauses the player it shows. |
| `appearance` | none | Live tile ([below](#live-tile-values)). Key down toggles the Mac between Light and Dark appearance through System Events (`osascript`); the first use asks for macOS Automation permission. |
| `screen` | `{ "mode": "lock" }` or `{ "mode": "sleep-display" }` | Locks the Mac's screen (`CGSession -suspend`) or puts only the displays to sleep (`pmset displaysleepnow`). `mode` defaults to `lock` when absent; any other value does nothing and fails with an error. It only affects the user's own Mac: no confirmation is asked, and no mode ever shuts down, restarts or logs out. |
| `quit-app` | none | **Sensitive.** Quits the frontmost app: Command-Q on a Mac, Alt-F4 on Windows (closes its window). |
| `focus-app` | `{ "bundleId": "com.apple.calculator" }` | Same as `open-app`: starts the app or brings it to the front. |
| `minimize-window` | `{ "mode": "minimize" }` or `"hide"` | Minimizes the active window (Command-M; Win+Down twice on Windows). `hide` hides the app on a Mac (Command-H). |
| `show-desktop` | none | F11 on a Mac, Win+D on Windows. |
| `tile-window` | `{ "place": "left" }` | `left`, `right`, `top`, `bottom`, `max` or `center`. A Mac uses the macOS 15 tiling keys (fn+Control with an arrow, F or C). Windows has `left`, `right` and `max` (Win+Arrow). |
| `next-monitor` | none | Moves the active window to the next screen, keeping its place on it (System Events on a Mac, Win+Shift+Right on Windows). |
| `switch-space` | `{ "direction": "right" }` | `left` or `right`: Control+Arrow on a Mac, Win+Control+Arrow on Windows. |
| `open-file` | `{ "path": "~/Downloads" }` | Opens a file or folder with its default app. Programs and scripts (`.app`, `.command`, `.sh`, `.exe`, `.bat`, `.ps1`, ...) are refused. A leading `~/` is the user's home. |
| `reveal-file` | `{ "path": "~/Downloads/a.zip" }` | Shows the file in Finder (`open -R`) or Explorer (`/select,`). |
| `empty-trash` | none | **Sensitive.** Empties the Trash (Finder) or the Recycle Bin (`SHEmptyRecycleBinW`, no prompt). |
| `eject-drive` | `{ "volume": "Backup" }` | A Mac: `diskutil eject /Volumes/<volume>`; the name is one folder name. Windows: a drive letter such as `E:` and the Explorer Eject verb. |
| `pin-window` | none | Windows only. Toggles always-on-top for the active window. |
| `stage-manager` | none | A Mac toggles Stage Manager (`com.apple.WindowManager GloballyEnabled`); Windows presses Win+Z (Snap layouts). |
| `mission-control` | none | Mission Control on a Mac, Task View (Win+Tab) on Windows. |
| `copy-text` | `{ "text": "..." }` | Puts the text on this computer's clipboard (no paste). |
| `clear-clipboard` | none | Empties this computer's clipboard. |
| `type-text` | `{ "text": "..." }` | Types the text key by key through the input queue (at most 2000 characters). |
| `mouse-click` | `{ "click": "left" }` | `left`, `double` or `right`, at the pointer. |
| `scroll` | `{ "direction": "down", "distance": "page" }` | `up`, `down`, `left`, `right`; `line` (60 px), `page` (300) or `far` (900). |
| `zoom` | `{ "direction": "in" }` | `in`, `out` or `reset`: Command (Control on Windows) with `=`, `-`, `0`. |
| `dictation` | none | Win+H on Windows; on a Mac the Edit > Start Dictation menu item of the frontmost app (English menus). |
| `shell-script` | `{ "command": "..." }` | **Sensitive, macOS only.** `/bin/zsh -c`, 60 s limit. Never in a shared profile. |
| `applescript` | `{ "language": "AppleScript", "script": "..." }` | **Sensitive, macOS only.** `osascript` (`AppleScript` or `JavaScript`), 60 s limit. Never in a shared profile. |
| `project-task` | `{ "folder": "~/code/app", "tool": "npm", "task": "build" }` | **Sensitive, macOS only.** `npm run`, `make` or `cargo` with one task name (letters, digits, `: _ . -`) in a login zsh, 10 min limit. Never in a shared profile. |

Paste, hotkey, and media require macOS Accessibility permission, detected via
`AXIsProcessTrusted` and reported in `permissions.accessibility`. Missing
permission produces an error alert before clipboard/input side effects. Enable
DuoDeck (or the responsible terminal during CLI development) under System
Settings → Privacy & Security → Accessibility. The engine shows
macOS's prompt only when the menu-bar app asks it to, and never grants permission
itself. Actions use fixed executable paths and argument
arrays; settings are never executed as shell or AppleScript source. Media uses
a fixed AppKit JavaScript bridge script with numeric media-key constants.
Failures include a diagnostic in `alert.message`; program actions have a 30s
timeout. Successful input posting cannot verify that the foreground app handled
it. Built-ins are not exposed through the legacy profile surface.

#### Live tile values

`cpu`, `memory`, `disk`, `battery`, `network`, `now-playing` and `appearance` are keypad-only, macOS-only, need no Accessibility permission and take no
settings; `volume` and `brightness` keys are the same live kind.
Their slots get a `value` object in `slot.render` (`image` and `title` stay `null`; a slot
without a live value has no `value` key):

| Action | `value` |
|---|---|
| `cpu` | `{ "kind": "cpu", "percent": 37.2 }`: busy share of all cores since the previous sample, 0–100, one decimal. |
| `memory` | `{ "kind": "memory", "percent": 62.4, "usedBytes": 10737418240, "totalBytes": 17179869184 }`: active + wired + compressed pages over installed memory (close to Activity Monitor's "Memory Used"). `percent` is `null` when it could not be read. |
| `disk` | `{ "kind": "disk", "percent": 75.0, "freeBytes": 122061322240, "totalBytes": 500000000000 }`: the startup disk (`df -k /`); used is what is not available. `percent` is `null` when it could not be read. |
| `battery` | `{ "kind": "battery", "percent": 87.0 \| null, "charging": false }`: `percent` is `null` on a Mac with no battery; `charging` is true on mains power (charging or full). |
| `network` | `{ "kind": "network", "downBps": 1200.0, "upBps": 40.0 }`: bytes per second received and sent over the physical interfaces (`en*`) since the previous sample. |
| `now-playing` | `{ "kind": "nowPlaying", "player": "Music" \| "Spotify", "title": "…", "artist": "…", "album": "…", "position": 83.4, "duration": 238.0, "playing": true, "art": "data:image/jpeg;base64,…" \| null }`. Nothing open, nothing playing, or Automation permission refused: `{ "kind": "nowPlaying", "playing": false, "title": null }`. |
| `appearance` | `{ "kind": "appearance", "mode": "light" \| "dark" }`: the Mac's current appearance, read from `defaults read -g AppleInterfaceStyle` — `Dark` means dark, a missing key means light. |
| `volume` (key) | `{ "kind": "volume", "muted": false, "percent": 62 }`: the default output device's mute state and level percentage (0–100). `percent` is `null` when it could not be read (a device without a volume control, or the system refused). Sampled every 400 ms while a volume key is shown, and at once after each press or `slot.level`. `percent` keeps the level while muted. |
| `brightness` (key) | `{ "kind": "brightness", "percent": 62 }`: the built-in display's level percentage (0–100). `percent` is `null` when it could not be read (no built-in display, or the display refused). Sampled every 1.5 s while a brightness key is shown, and at once after each press or `slot.level`. |

`position` and `duration` are seconds. The phone interpolates `position` while `playing`.
`art` is JPEG or PNG, at most 256 KiB, else `null`; it is read once per track and repeated in each render.
Key down on `now-playing` runs a fixed script that plays or pauses the playing player (Music or Spotify),
otherwise the first one with a track; it never launches a player and no setting becomes script text. The
first use asks for macOS Automation permission. Key down on `appearance` runs a fixed `osascript` line
that tells System Events to flip dark mode; its first use asks for macOS Automation permission too, and a
press that is refused (or still waiting on the prompt) fails with an error alert — press again after granting.

Rates: each kind is sampled every 2 s. A render is sent when the value changed, and while a track plays
also when the playhead jumps (a seek) and when 5 s have passed since the last render, so in practice
every 6 s (the check runs on the 2 s poll). The CPU comes from `host_statistics`; the player from `osascript`; memory, disk,
battery and network from fixed system programs (`vm_stat` and `sysctl`, `df`, `pmset`, `netstat`) run with argument arrays, no shell; the
appearance from `defaults`.

**Battery rule:** a kind is sampled only while at least one connected phone has a slot of that action in
its current `slots.show`. With none visible the engine runs no timer, reads no counters and starts no
`osascript`. A `slots.show` that adds such a slot gets its first render within about a second; removing the
slot (or disconnecting) stops sampling at the next wake-up. A retained slot keeps its value across
`slots.show`.

## OBS on this computer

| Type | Direction | Payload |
|---|---|---|
| `obs.connection` | request | `{}` → `{ "state": "ready", "port": 4455, "password": "…" }`, `{ "state": "off" }` or `{ "state": "missing" }` |

Lets a phone connect to OBS on a paired computer without anyone typing an address, port or password. The engine reads
OBS's own WebSocket server settings from OBS's config folder (`obs-studio` under `~/Library/Application Support` on macOS,
`%APPDATA%` on Windows, `$XDG_CONFIG_HOME` or `~/.config` elsewhere): `plugin_config/obs-websocket/config.json`
(obs-websocket 5.1 and later), else the `[OBSWebSocket]` section of `user.ini` or `global.ini` (5.0). `ready`: the server
is on; `port` is its port and `password` is present only when OBS asks for one. `off`: OBS is there but its WebSocket
server is off (Tools > WebSocket Server Settings). `missing`: OBS has never run for this user. It needs `hello`, like every
request but pairing, so the password only travels over the paired, pinned connection; the engine never logs it and never
changes OBS's settings. The phone asks only when someone taps the computer while connecting OBS, and keeps the password in
its secret store. An engine that has it says `"obsConnection": true` in `engine.info`; an older one has no such request,
and the phone falls back to the computer's address with the default port.

## Installed apps

| Type | Direction | Payload |
|---|---|---|
| `engine.apps` | request | `{ "refresh": false }` → `{ "apps": [ { "name": "Calculator", "bundleId": "com.apple.calculator", "path": "/System/Applications/Calculator.app", "iconPngBase64": "iVBOR…" } ], "scannedAt": 1797140000 }` |

| `app.icon` | request | `{ "bundleId": "com.apple.calculator", "size": 256 }` → `{ "bundleId": "com.apple.calculator", "size": 256, "iconPngBase64": "iVBOR…" }` |

`app.icon` returns one installed app's icon, for a key that draws it larger than the list's 64 px. It needs `hello`, like
every request but pairing. An engine that has it says so in `engine.info`: `"appIcon": { "maxSize": 256 }` (`null` where
there is none); clients must not send `app.icon` without it. `size` is brought into 16...256 and defaults to 256.
`bundleId` must be an app in the `engine.apps` list (the engine takes the path from that list, never from the request).
The reply's base64 is at most 250000 characters. Rendered icons are cached in memory, 64 at most, until the app changes;
one is rendered at a time. Errors: `invalid_request`, `unknown_app`, `icon_unavailable`, `apps_unavailable`.

On Windows the list is the Start menu (`Get-StartApps`): `name`, and the app's AppID as `bundleId`; there is no `path`
and no icon (`appIcon` is `null`, `iconPngBase64` absent), and the built-in `open-app` starts the AppID through
`shell:AppsFolder`. Other systems return an empty list. On macOS apps come from `/Applications`, `~/Applications` and
`/System/Applications`, one folder level down (so `Utilities` is included); background-only helpers
(`LSUIElement`, `LSBackgroundOnly`) are left out; sorted by name. `iconPngBase64` is the plain base64 of a
PNG (no `data:` prefix), 64 x 64 px whatever the display scale (so the reply stays small): the icon NSWorkspace shows in Finder.
The list is cached in memory and in `apps.json` next to the other engine data, so the picker opens at
once; a cache older than 10 minutes is returned immediately and rescanned in the background. The first
scan on a machine takes about a second (0.6 s for 63 apps measured); `refresh: true` waits for a new
scan. The scan runs off the socket loop. Pass the chosen `bundleId` to the built-in `open-app` action.

## Pointer and keyboard

Trackpad and keyboard profiles send input events (phone → engine, `data` payload, no reply). They need
`hello`; unauthenticated or revoked sockets are ignored. The engine posts them with CGEvent, which needs
the macOS Accessibility permission (`permissions.accessibility` in `engine.info`).

| Type | Payload | Effect |
|---|---|---|
| `pointer.move` | `{ "dx": 3.5, "dy": -1 }` | Move the cursor by this many points relative to where it is now (the physical mouse still works). Fractions are fine; each value is within ±10000. Clamped to the desktop. While a button is held the engine posts drag events. |
| `pointer.button` | `{ "button": "left" \| "right" \| "middle", "down": true }` | Press or release. `right` is the secondary click. Double/triple click counts are derived (same button, within 500 ms and 4 pt). Held modifiers (`key.modifiers`) ride on the event, so control+click and cmd+click work. The engine releases nothing for you: send `down: false`. |
| `pointer.scroll` | `{ "dx": 0, "dy": 12 }` | Pixel scroll with the sign of a natural-scrolling finger drag: positive `dy` moves content down (shows what is above), positive `dx` moves content right. |
| `key.text` | `{ "text": "Héllo\n" }` | Type this text (1–4096 characters, Unicode and emoji included). `\n` presses Return, `\t` presses Tab. Independent of the keyboard layout. |
| `key.combo` | `{ "keys": ["cmd", "shift", "4"] }` or `{ "keys": "ctrl+left" }` | One non-modifier key plus any modifiers (`cmd`, `shift`, `alt`/`option`, `ctrl`, `fn`), at most 8 names. Keys: `a`–`z`, `0`–`9`, punctuation (`-`, `=`, `[`, `]`, `;`, `'`, `,`, `.`, `/`, `\`, `` ` ``), `space`, `tab`, `return`, `esc`, `delete`, `forwarddelete`, `home`, `end`, `pageup`, `pagedown`, `left`, `right`, `up`, `down`, `f1`–`f20`. Posts key down then up, with the named modifiers plus any held by `key.modifiers`. The key is a physical key code, so this is what a hardware keyboard sends (use it, not `key.text`, for a keyboard that has to work with shortcuts). |
| `key.modifiers` | `{ "keys": ["cmd", "shift"] }` | The modifiers held down **now**, as the whole set: the engine presses the modifier keys that are new and releases those that are gone (an empty list releases all). While held they ride on every `key.combo`, `pointer.button`, `pointer.move` and `pointer.scroll`, so a phone can hold Command and tap Tab repeatedly (the app switcher stays open) or control+click. Names: `cmd`, `shift`, `alt`/`option`, `ctrl`, `fn`. Safety: the engine releases everything when the phone's socket closes and after 60 s with no input at all. |
| `key.system` | `{ "key": "volumeup" }` | A key that is not a keyboard key to macOS, pressed and released: `volumeup`, `volumedown`, `mute`, `brightnessup`, `brightnessdown`, `playpause`, `next`, `previous` (a MacBook's function row). |

**On Windows** the same messages work with these differences. `os` in `engine.info` is `windows`, and no permission is needed (`permissions.accessibility` is always `true`; the system drops input only for windows of an elevated program). `cmd`/`command` is the shortcut key, so it presses **Control** (a profile written for a Mac copies and pastes the same way); `win`/`windows`/`super`/`meta` is the Windows key; `fn` and `option` map to nothing and Alt. Key codes stay macOS virtual key codes (US layout positions) and are translated to Windows virtual keys. `key.system` has no `brightnessup`/`brightnessdown` (no such keys exist; the call fails). `hotkey` and `paste` built-in actions (`paste` puts the text on the clipboard, then presses Control+V) and `media` work; `open-link` opens the default browser. The installed-apps list, volume and brightness dials and the CPU, memory, disk, battery, network and now-playing tiles work: volume through Core Audio, brightness through WMI (laptop panels only; a desktop monitor reports `Not available` and the action is marked unavailable), battery through the power status, now playing through the system media session (any app that shows in the Windows volume flyout; no artwork). The network tile counts with 32-bit Windows counters, so one sample is lost when they wrap at 4 GB. The scrub dial and the `skip` action work through the system media session. Screen streaming, Shortcuts, appearance and lock/sleep are not available and are marked unavailable in `engine.info`.

Invalid events (bad numbers, unknown key names) are logged and dropped; the socket stays up. When
Accessibility is not granted the engine drops the events and sends at most one
`{ "type": "input.error", "data": { "code": "accessibility_required", "message": "…" } }` per 3 seconds.

**Latency.** Target: **under 10 ms engine side**, from the engine receiving the frame to `CGEventPost`.
The path takes no host lock and builds no JSON tree: the socket loop parses the frame into a small typed
event and hands it to one input thread, which coalesces consecutive `pointer.move` events (and
consecutive `pointer.scroll` events) into one, so a burst of touch samples never builds a queue. Order
against buttons, text and combos is kept. Measured on an Apple silicon Mac (debug build, `tools/test-input.mjs`): mean 0.1–0.2 ms and
worst under 1 ms over a 250 Hz drag, and worst 3.2–3.8 ms for real CGEvent posts. The control socket's
`status` reports `input: { events, coalesced, failed, meanUs, maxUs, overTarget, targetUs, accessibility }`.
The phone should send at most one `pointer.move` per display frame and add up the samples between frames;
network latency (Wi-Fi, TLS) is on top of the engine figure.

## Rejected `slots.show` and connection state

A user reported that, while the engine was running and the phone showed it connected, adding plugin
actions made the phone show "No connection". `tools/test-connection-resilience.mjs`
reproduces the flow against a real engine (a connected session, a 2.4 s `plugin.install`, then
`slots.show` with the new plugin's action) and shows:

- **The engine does not drop the connection.** A `slots.show` the engine cannot accept (action not
  installed on this computer, an action that does not support the slot's controller, state or position out
  of range) gets an ordinary error response, `{ "ok": false, "error": { "code": "invalid_request",
  "message": "action not installed: com.example.action" } }`, the live deck stays as it was, and the same
  socket answers the next request. During a slow `plugin.install` 84 `engine.info`/`slots.show` round
  trips took about 1 ms on average and 3–21 ms at worst.
- **The app turns that error into a dead connection.** In `EngineClient.session` the `slots.show` request
  runs inside the session's coroutine scope (`desired.collect { … request("slots.show", …) }`). When the
  engine answers `ok: false`, `request` throws `EngineException`, the exception cancels the whole session,
  and the `catch` in `start()` reports it as `online = false` with a connection error: "No connection".
  The loop then reconnects, sends the same `desired` slots, gets the same rejection, and repeats. That
  matches "connected, then No connection after adding an action".
- Likely triggers: an action the picker offered but this computer does not have (a plugin installed on
  another computer, or an install that has not finished), or a dial-only (`Encoder`) action placed on a
  key (`controllers` in `engine.info` lists what each action supports).

What the app should do: treat `ok: false` from `slots.show` as a request failure, not a transport
failure (catch `EngineException` there, keep the session, show the key as unavailable); send
`"partial": true` so one bad slot does not reject the deck; filter the picker by `controllers` and by what
`engine.info` lists for that computer.

`slots.show` accepts an optional `"partial": true`. Slots that cannot be shown are skipped and listed:
`{ "slots": 11, "rejected": [ { "slotId": "…", "message": "action not installed: …" } ] }` (the
`rejected` array is present only in partial mode). Duplicate `slotId`s and duplicate positions still
fail the whole request. Without `partial` the behaviour is unchanged: all or nothing.

Engine-side hardening done at the same time: `AXIsProcessTrusted` (asks the TCC daemon) and the HID idle
time used to be called inside `engine.info` under the engine's global lock and inside each phone's
socket loop. A slow daemon would have stalled every phone's pings and `slots.show` until the app's 15 s
ping timeout dropped the connection. Both are now sampled every 250 ms by one background thread and only
read by callers, so neither can block a socket. (This also stopped four unit tests from hanging in
sandboxed sessions.)

## Plugin management surface

All plugin management requests require `hello` first. Mutating operations
(`plugin.install`, `plugin.update`, `plugin.remove`) are serialized by the
engine and never block deck key routing during network downloads. Each request runs
off the phone socket's read loop: `plugin.progress` frames keep flowing, other
requests are answered, pings are served and a device revocation closes the socket
mid-install. An install that has started is not aborted when the phone leaves; it
finishes. At most 4 plugin requests per connection run at once; the fifth gets
`busy`.

| Type | Direction | Payload |
|---|---|---|
| `plugin.catalogue` | request | `{}` → `{ "schemaVersion": 1, "updatedAt": "…", "plugins": [ … ] }` matching `catalogue/schema.json`. Each plugin may carry `icon`: its own icon as a PNG data URI. The catalogue file stores no images, only `iconUrl` (a PNG in the plugin's repository pinned to a commit, `catalogue/tools/resolve-icon-urls.mjs`); the engine fills `icon` in per request, from the installed bundle when the plugin is installed, else from its on-disk cache, else by downloading `iconUrl` once (5 s, at most 256 KiB, PNG only). A plugin whose icon cannot be fetched has no `icon`. The app shows it in marketplace rows and detail and on the action picker's rows |
| `catalogue.refresh` | request | `{}` → `{ "updatedAt": "…", "changed": false }`. Looks for a newer catalogue now; `updatedAt` is the one in use afterwards. For a phone that knows a plugin the engine does not (`plugin.install` said `not_found`). The engine looks at most once every 30 seconds, whoever asks: sooner answers with the catalogue in use. `catalogue_unavailable` when the look failed; the catalogue in use stays. Only an engine with `"catalogueRefresh": true` in `engine.info` has it |
| `plugin.list` | request | `{}` → `{ "plugins": [ { "id": "…", "name": "…", "version": "…", "connected": true, "builtin": false, "sideloaded": false, "sha256": null, "actions": [ … ] } ] }`. `sideloaded`: the bundle came from a phone, not the catalogue, and `sha256` is its archive's hash; `engine.info` carries `sideloaded` too |
| `plugin.install` | request | `{ "id": "com.ntanis.essentials-for-spotify" }` → `{ "id": "…", "version": "…", "installed": true }` |
| `plugin.update` | request | `{ "id": "com.ntanis.essentials-for-spotify" }` → `{ "id": "…", "previousVersion": "…", "version": "…", "updated": true }` (or `{ "id": "…", "version": "…", "updated": false }` when already current) |
| `plugin.remove` | request | `{ "id": "com.ntanis.essentials-for-spotify" }` → `{ "id": "…", "removed": true }` |
| `plugin.upload.start` | request | `{ "sizeBytes": 123456, "sha256": "<64 hex>" }` → `{ "uploadId": "…", "chunkBytes": 1048576 }`. See [Plugin files from the phone](#plugin-files-from-the-phone) |
| `plugin.upload.chunk` | request | `{ "uploadId": "…", "offset": 0, "data": "<base64>" }` → `{ "received": 1048576 }` |
| `plugin.sideload` | request | `{ "uploadId": "…", "sha256": "<64 hex>", "replace": false }` → `{ "id": "…", "version": "…", "installed": true, "updated": false, "sideloaded": true, "sha256": "<64 hex>" }` |
| `plugin.progress` | event | `{ "id": "…", "stage": "downloading" \| "verifying" \| "extracting" \| "starting", "bytesDownloaded": 1024, "totalBytes": 4096, "percent": 25 }` (byte/percent fields are present during `downloading` and `verifying`) |
| `plugin.installed` | event | `{ "id": "…", "version": "…", "updated": false }` (includes `"previousVersion"` when `updated` is `true`) |
| `plugin.removed` | event | `{ "id": "…" }` |

Security and lifecycle rules:

- `plugin.install` and `plugin.update` always resolve download URLs and expected
  SHA-256 checksums from the engine's configured catalogue (never from
  phone-supplied URLs). Archives are capped at 256 MiB, verified against the
  catalogue SHA-256 before extraction, unpacked into a temporary staging
  directory with zip-slip path containment, validated against `manifest.json`
  (including UUID match and executable runtime for the host OS), and moved into
  `<pluginsDir>/<id>.sdPlugin`.
- Installed and updated plugins are registered into the live host and launched
  immediately (Node.js or native binary for the host OS/architecture); removed
  plugins are terminated and reaped before their bundle directory is deleted.
- The built-in computer plugin (`com.duodeck.computer`) appears in `plugin.list`
  with `"builtin": true` and cannot be installed, updated, or removed.
- **Where the catalogue comes from.** With a signing key pinned in the engine
  (`PUBLIC_KEY` in `engine/src/install/remote.rs`), the engine fetches
  `https://orlando-umbrella.github.io/duodeck-desktop/catalogue/catalogue.json` and
  `catalogue.json.sig` (base64 Ed25519 signature of the exact JSON bytes) at start, every 15 minutes (a
  conditional request with the `ETag` of the last file that verified) and on `catalogue.refresh`,
  verifies the signature, and keeps the last good pair in `<dataDir>/Catalogue/` (re-verified on
  every start). It uses the newest of the built-in copy, the cache and the fetched copy by
  (`schemaVersion`, `updatedAt`); `updatedAt` must be `YYYY-MM-DDTHH:MM:SSZ`. An unsigned, badly signed,
  unparseable or older catalogue (rollback) is refused and the one in use stays. With no key pinned,
  or nothing fetched yet, the built-in copy is used. `plugin.catalogue`, `plugin.install` and
  `plugin.update` all read the catalogue in use, and downloads keep their SHA-256 and size pins.
  `--catalogue PATH|URL` / `DUODECK_CATALOGUE` remain unsigned developer overrides.
- Error codes returned on `ok: false`: `invalid_request`, `not_found`,
  `already_installed`, `unsupported_os`, `unsupported_runtime`,
  `catalogue_unavailable`, `download_failed`, `checksum_mismatch`,
  `install_failed`, `busy`, and for plugin files `too_large`, `invalid_plugin`, `protected_plugin`. A failed `plugin.update` restores and relaunches the
  previous version.

### Button looks

The catalogue may carry `buttons`: what a phone calls a button and how it draws it, by action id (a phone action, a built-in
computer action or a plugin's action). The phone reads it straight from the signed file, with the same signature check and
rollback rule as the engine, so a name, a symbol or an off switch changes without any release. The engine reads nothing in it
and passes it on in `plugin.catalogue`; a phone must not use that copy, because only the signed file is checked.

```json
"buttons": {
  "com.example.lamp.toggle": {
    "name": "Lamp",
    "symbol": { "default": "lightbulb", "on": "lightbulb-filament" },
    "search": "light bulb desk",
    "summary": "Turns a lamp on or off",
    "new": { "text": "Now with brightness", "date": "2026-12-20" }
  },
  "com.example.gate.open": { "off": "Opens twice on some gates. A fix is on its way." }
}
```

| Field | Meaning | Limit |
|---|---|---|
| `name` | what the button is called in lists, and on a key with no label of its own | 1–40 characters |
| `symbol` | a Phosphor name, or one per state. States: the action's own `command` or `mode` setting (`next`, `up`), `on` / `off` for a key that reports it, `playing` / `paused` for a music key, and `default` | `a-z 0-9 -`, 40 |
| `size` | the symbol's size over a picture: `small`, `medium`, `large` | |
| `search` | more words that find it | 200 |
| `summary` | one line under its name in lists | 80 |
| `new` | `{ "text", "date" }`: shown instead of the summary for 30 days from `date` (`YYYY-MM-DD`) | 60 |
| `off` | the button is broken or unsafe; the text says why. The key stays, dimmed; a press anywhere runs nothing and shows the reason | 1–120 |
| `supersedes` | ids of plugins this button replaces: they are not offered. Once any entry has it, the lists together replace the phone's built-in one | 20 |

What the person chose for a key (its label, icon and colour) always wins. A field a phone does not know is ignored, a symbol it
cannot draw falls back to the built-in one, and an entry that breaks a rule above is skipped alone. There is no field for what a
press runs, its settings or its confirmation, and an entry for an id the phone does not know does nothing: the block cannot add
or change an action.

### Plugin files from the phone

A person can open a `.streamDeckPlugin` file on the phone and install it on a paired computer. Nobody at DuoDeck reviewed
such a file, so the phone must say so before it sends one. An engine that accepts them reports
`"pluginUpload": { "maxBytes": 67108864 }` in `engine.info`; without it the phone asks for a Mac update.

1. `plugin.upload.start` announces the size (at most `maxBytes`, else `too_large`) and the SHA-256. One upload per
   connection: a new one replaces it. An upload belongs to its connection and dies with it, or after 15 minutes.
2. `plugin.upload.chunk` sends the bytes in order, at most `chunkBytes` raw bytes each, waiting for each answer. A chunk at
   the wrong `offset`, too large or beyond the announced size ends the upload.
3. `plugin.sideload` names the upload and the SHA-256 again. The engine hashes what it received; the two must match
   (`checksum_mismatch`). The answer echoes the hash.

After that a plugin file takes the same path as a catalogue install: the same zip limits and path containment, staging,
manifest validation, launch, environment and removal (`plugin.remove`). In addition:

- A manifest or Node.js code that is not text is an encrypted Elgato Marketplace (DRM) package: `protected_plugin`. The
  engine never tries to decrypt one.
- A manifest whose `OS` list leaves out the computer's system is `unsupported_os`. Any other unusable archive or manifest
  (HTML runtime included) is `invalid_plugin`.
- `com.duodeck.*` ids are reserved for DuoDeck's own plugins.
- If the plugin is already installed the answer is `already_installed`, unless `replace` is `true`; then it is
  swapped like an update and the old version comes back if the new one does not start.
- The bundle keeps a marker with the archive's SHA-256 (`.duodeck-sideloaded.json`), reported as `sideloaded`.
  `plugin.update` replaces a side-loaded copy with the catalogue's version when the catalogue has that id.

A side-loaded plugin is ordinary code running as the computer's user, exactly like a plugin installed by hand. Only a
paired phone can send one.

## Declared settings and faces

An action may describe its settings, glyph and live face as data in its manifest, so the phone draws
a native settings form and key face for it with no phone release. Plugin code still runs only on the
computer; the phone renders the declaration. Manifest (per action):

```json
"DuoDeck": {
  "Settings": [
    { "key": "mode", "type": "enum", "label": "Mode", "default": "up",
      "options": [ { "value": "up", "label": "Up" }, { "value": "down", "label": "Down" } ] },
    { "key": "level", "type": "number", "label": "Level", "min": 0, "max": 100, "step": 5 },
    { "key": "entityId", "type": "entity", "label": "Light", "integration": "home-assistant" }
  ],
  "Icon": "lightbulb",
  "Live": "level"
}
```

| `type` | Value stored under `key` in the action's settings | Fields |
|---|---|---|
| `enum` | one option `value` (string or number); with `"multiple": true`, an array of them | `options` (1–200, unique values), `default`, `multiple` |
| `number` | a number | `min`, `max`, `step` (> 0), `default` |
| `text` | a string | `default` |
| `toggle` | `true` / `false` | `default` |
| `app` | a bundle id from [`engine.apps`](#installed-apps); `key` must be `bundleId` (the phone also stores `appName`) | none |
| `entity` | a device id of the named integration (the phone's own integration, for example `home-assistant`); `key` must be `entityId` | `integration` (required), no `default` |

Any setting may carry `"required": true`: the phone does not save the key until it has a value.

`label` (1–80 characters) is required on every setting; `key` is 1–64 letters, digits, `_`, `-`, `.`,
unique per action; at most 32 settings. `options` only on `enum`, `min`/`max`/`step` only on `number`,
`integration` only on `entity`; a `default` must fit its type and range. `Icon` is a glyph name
(lowercase letters, digits, `-`; the phone's Phosphor set, for example `lightbulb`). `Live` is one of:

| `Live` | The plugin sends | Phone draws |
|---|---|---|
| `level` | `setFeedback` `{ "value": 0–100 }` on the key | a level |
| `onoff` | `setFeedback` `{ "on": true \| false }` on the key | on / off state |
| `text` | `setFeedback` `{ "text": "…" }` (at most 64 characters) on the key | the text |
| `image` | `setImage` as usual | the image, full bleed |

An unknown `type` or `Live`, or any rule above broken, makes the manifest invalid: the bundle is
skipped at discovery and refused at install (`install_failed`). `setFeedback` on a **key** is accepted
only for actions that declare `Live`; the reading becomes the slot's `slot.render`
`value`: `{ "kind": "declared", "live": "level", "value": 40.0 }`, `{ "kind": "declared", "live":
"onoff", "on": true }` or `{ "kind": "declared", "live": "text", "text": "21°" }`, plus the face fields below. A repeated identical
reading sends nothing, and a kept slot keeps its value across `slots.show`, like the live tiles.
(`setFeedback` on a dial is unchanged.)

### Richer faces

Next to its own reading, `setFeedback` on a key may carry these fields. They are one flat set for `level`, `onoff` and `text`;
the engine checks them and hands them on in `value`, and the phone places them.

| Field | Value |
|---|---|
| `detail` | a second line, at most 32 characters |
| `number` | the big figure, as text of at most 8 characters (`"62"`, `"1:30"`) |
| `unit` | after the number, at most 6 characters; needs `number` |
| `bar` or `ring` | a share, 0–100. One of the two, and it replaces the plain drawing of a `level` |
| `glyph` | a glyph name; send the one for the state the key is in |
| `cap` | the keycap's colour: `cream`, `charcoal` or `accent` |

```json
{ "event": "setFeedback", "context": "…",
  "payload": { "value": 62, "ring": 62, "number": "62", "unit": "%", "detail": "L 91 · R 89", "cap": "cream" } }
```

`null`, empty text and a missing field mean "not set"; each `setFeedback` replaces the whole face. Over a limit, both `bar` and
`ring`, or an unknown `cap` refuses the feedback. An `image` action takes only `glyph`: drawn over the picture, `""` removes it.

Always send the plain reading too. An engine from before these fields drops them, and a phone that does not know them draws the
plain face. For the same reason they are fields and not a new `Live` kind, which older engines would refuse to install.

In `engine.info` and `plugin.list`, an action that declares any of this carries `duodeck`, the same
data in camelCase JSON (only the fields that are set):

```json
{ "uuid": "com.example.light.level", "name": "Light", "icon": "data:…", "keyImage": "data:…", "controllers": ["Keypad"],
  "duodeck": { "settings": [ { "key": "level", "type": "number", "label": "Level", "min": 0.0, "max": 100.0, "step": 5.0 } ],
               "icon": "lightbulb", "live": "level" } }
```

The built-in computer actions declare theirs the same way (settings for `open-link`, `open-app`,
`shortcut`, `paste`, `hotkey` (key list and `multiple` modifiers), `media` and `screen`,
plus a glyph for every built-in). Live tiles keep their own `value` kinds ([above](#live-tile-values)),
so no built-in declares `Live`.

## Dials and touch strip (engine built)

A phone Dials panel sends `slots.show` entries with `controller: "Encoder"`.
Encoder `position` is its zero-based dial index (less than `geometry.dials`),
independent of key positions. The engine emits SDK coordinates `{row: 0,
column: position}`, controller `Encoder`, and device type 7 (Stream Deck +)
when the deck has dials. `willAppear`, `willDisappear`, settings and alerts use
the same stable `slotId` context and session ownership as keys. Key events
cannot activate encoder slots. The profile surface does not expose encoder slots.

Phone events use `data`, require `hello` and `slots.show`, and have no reply:

| Type | Payload | Elgato event |
|---|---|---|
| `dial.rotate` | `{ "slotId": "volume", "ticks": -2, "pressed": false }` | `dialRotate`; signed 32-bit integer ticks, boolean pressed |
| `dial.down` / `dial.up` | `{ "slotId": "volume" }` | `dialDown` / `dialUp` |
| `strip.touch` | `{ "slotId": "volume", "x": 100, "y": 50, "long": true }` | `touchTap` with `tapPos: [100, 50]`, `hold: true` |

Touch coordinates are integer pixels **local to that dial's 200×100 strip
region**, `x: 0..199`, `y: 0..99`. Touch requires `geometry.strip: true`.
Invalid input, unknown slots, wrong controllers and session mismatches are
rejected without dispatch to a plugin (logged for events without an `id`).

`dial.render` is a full current snapshot, emitted after `slots.show` and on
`setFeedback`, `setFeedbackLayout` or `setTriggerDescription`:

```json
{
  "type": "dial.render",
  "data": {
    "slotId": "volume",
    "layout": "$B1",
    "values": { "title": "Volume", "value": "-6 dB", "indicator": { "value": 75 } },
    "triggerDescription": { "rotate": "Volume", "push": "Mute" }
  }
}
```

`level` (optional, 0..1) is how far through its range a first-party dial is. The phone draws it as an arc
around the dial and may use it for the bump at the ends of the range. Plugin feedback never sets it (the phone
derives the same from the first `bar` item); it is absent when the dial has no range.

`layout` is one of `$X1`, `$A0`, `$A1`, `$B1`, `$B2`, `$C1`, or the resolved
custom layout JSON object (`id`, `items`, optional `controller`), never a path
on the computer. Initial layout/trigger descriptions come from the action's
manifest `Encoder`; absent layout defaults to `$A0`. SDK custom-layout file
paths are constrained to the plugin bundle; inline layout JSON is also accepted.
Pixmap values and feedback image paths are embedded as image data URLs.
`setFeedback` patches named elements and their properties; the event contains
the accumulated values. A layout change clears previous values. Trigger
descriptions replace the previous object and use `rotate`, `push`, `touch`,
`longTouch`. Unchanged slots retain feedback across repeated `slots.show`.
The phone renders these layouts; engine support does not imply phone UI support.

### What the phone does with them

- A dials panel holds **4 dials** (a 2 x 2 module grid, each row one glass strip over its two dials). On `slots.show` its
  slots are `Encoder` slots at position `panelIndex * 4 + dial` over the panels on screen (so the right panel of the open
  Duo starts at 4, whatever the left panel is) and `geometry.dials` is `4 * panels on screen`, `strip: true`, whenever a
  dials panel is shown. Keys keep their own coordinates.
- An action is only sent as `Encoder` if the engine's `engine.info` lists `Encoder` in its `controllers`; the editor's
  picker offers only those, because one bad slot would make the engine refuse the whole replacement.
- One turn gesture = one `dial.rotate` with the whole detents it completed (15 degrees of ring or ~26 dp of swipe each,
  positive clockwise/up, remainders carried), `pressed: false` (a second finger is not read). A tap on the centre sends
  `dial.down` then `dial.up`. A tap on a strip segment sends `strip.touch` with `x`/`y` scaled into 0..199 / 0..99 of
  that segment, `long: true` for a long press.
- Layouts: all six built-ins and custom layouts (`text`, `pixmap`, `bar`, `gbar` items on the 200 x 100 canvas; values may be
  plain or property objects; colours and gradient strings). SVG icons (what OBS Tools sends) render on iOS; on Android an
  SVG pixmap is left out until a decoder is added.
- Phone (built-in) dials never touch the network: Flashlight brightness and Home Assistant light brightness / media
  player volume (5% a detent; the level rides on the event, not in the saved settings).

### First-party dial actions on the Mac

Three built-ins under `com.duodeck.computer.` declare `controllers: ["Encoder"]`
and are placed with `slots.show` like any dial action. They run in the engine, not in a plugin process.
`volume` and `brightness` additionally declare `Keypad` (all other built-ins are keys only): as keys they
take `slot.level`, and their key faces show the live `volume` / `brightness` values. None takes settings.

| Suffix | Rotate (per detent) | Push (`dial.down`) | `dial.render` value |
|---|---|---|---|
| `volume` | ±5 % of the default output device's volume (Core Audio `VirtualMainVolume`); turning up from muted unmutes | toggle mute | `62%`, `Muted`, or `No volume control` (HDMI and some DACs have none) |
| `brightness` | ±5 % of the **built-in** display (private `DisplayServices`, loaded at run time) | none | `70%`, or `No built-in display` |
| `scrub` | ±5 s in Music or Spotify, whichever is playing (else the one that is open) | play / pause | `1:23 / 3:45`, or `Nothing playing` |

`brightness` reports `available: false` in `engine.info` on a Mac with no built-in display (a Mac mini, a closed
clamshell); external displays are not supported. Scrub follows only scriptable players: the system-wide
"now playing" (MediaRemote) is private and restricted from macOS 15.4. Music or Spotify asks for Automation
permission on first use; a denial shows `Unavailable`.

**Live values.** The engine reads these from the Mac **only for dials (or volume and brightness keys) a phone has in its current `slots.show`**.
Volume is read every 400 ms, brightness every 1.5 s, scrub every 1 s (it starts a short script); a rotate, push or
key press also reads at once. With no such slot visible the sampler task sleeps and does nothing. On every change the engine
sends a `dial.render` (full snapshot, with `level`) to that phone, and the visible keys' `slot.render` `value`; unchanged readings send nothing. So a volume set
on the Mac, in the menu bar or by another app, moves the arc within half a second. A dial's layout is the custom
`duodeck.level` layout (a title and one large value); the trigger descriptions are `rotate` (the name) and, where
there is one, `push`.

Follow-up, not built: **per-app volume.** macOS has no "set app volume" API. It needs a Core Audio process tap
(`AudioHardwareCreateProcessTap`, macOS 14.2+) feeding a private aggregate device that applies the gain, and the
**System Audio Recording** permission, which the engine would request by `NSAudioCaptureUsageDescription` in its
Info.plist and which a launch agent cannot show a prompt for without a bundle. Design: `engine.audioApps`
lists apps currently producing sound; a `per-app-volume` dial takes `{ "bundleId": "…" }`.

## Plugin settings pages (engine built)

| Type | Direction | Payload |
|---|---|---|
| `inspector.open` | phone → engine request | `{ "slotId": "button-uuid" }` → `{ "url": "https://<engine LAN host>:7878/inspector/<token>/ui/increment-counter.html" }` |

Requires `hello` and a visible `slots.show` slot owned by that phone session.
The action's `PropertyInspectorPath` overrides the plugin-level path. Built-ins
and actions without a property inspector return `invalid_request`. HTTPS uses the
same host and port as the phone WebSocket. Open the returned URL directly in the
phone's web view; no phone-local HTTP server is needed.

The engine serves plugin HTML and relative JS/CSS/image/font assets with proper
MIME types, bundle containment (including symlinks), `Cache-Control: no-store`
and `Referrer-Policy: no-referrer`. Each URL is a bearer capability limited to
one slot/session/plugin, expires **five minutes after opening**, and is revoked
when that slot is hidden/replaced, its phone disconnects, or its plugin is
removed. Invalid/expired asset or WebSocket tokens return HTTP 401; escaping or
missing paths return 404. At most 64 live inspector URLs are permitted. Open a
new inspector URL after expiry. These capabilities are minted only after an authenticated `hello` and become invalid on device revocation.

An injected bridge calls the unmodified page's
`connectElgatoStreamDeckSocket(port, uuid, registerEvent, info, actionInfo)` after
load. `info` and `actionInfo` are serialized JSON; actionInfo contains the
current action UUID, device, slot context, controller, coordinates and settings.
`uuid` is the token-scoped inspector registration identity;
`registerEvent` is `registerPropertyInspector`. A page that uses the documented
`ws://127.0.0.1:<port>` / `ws://localhost:<port>` connection is redirected to WSS over TLS (WS only in insecure development mode), by the
bridge to `/inspector-socket/<token>` on the engine's LAN host. Unrelated sockets
are left alone. The plugin SDK listener remains on loopback.

After registration, the engine relays:

- `sendToPlugin` to the owning plugin, replacing the page context with the slot's
  context and supplying the authoritative action UUID; `sendToPropertyInspector`
  returns to registered inspectors for that slot.
- Page `setSettings` as an exact replacement of the engine's in-memory copy,
  `slot.settings` to the phone for persistence, and `didReceiveSettings` to the
  plugin and page. `getSettings` returns current settings to the requester and
  preserves its optional request `id`.
- Plugin `setSettings` to the phone and active page. A retained slot's settings
  edit through `slots.show` also reaches the page via `didReceiveSettings`.
- `getGlobalSettings` / `setGlobalSettings` using the plugin's computer-local
  store. Global settings remain distinct from the phone-owned per-slot settings.
- `propertyInspectorDidAppear` / `propertyInspectorDidDisappear` to the plugin
  for page connection and teardown. Active sockets close on expiry/revocation.

Pages may use their inspector UUID or action context in commands; attempts to
address another slot are rejected. Only the inspector SDK command subset is
accepted. Per-slot settings are never saved on the engine's disk.

Implementation references: Elgato's public [WebSocket plugin API](https://docs.elgato.com/streamdeck/sdk/references/websocket/plugin/),
[property-inspector contract](https://docs.elgato.com/streamdeck/sdk/references/websocket/ui/)
and [custom layouts](https://docs.elgato.com/streamdeck/sdk/references/layouts/).

Reproducible engine proofs (Node 22+; counter bundle built/installed as described
in `engine/README.md`; temporary dependencies live outside the repo):

```sh
npm install --prefix /tmp/duodeck-test ws playwright
PLAYWRIGHT_BROWSERS_PATH=/tmp/duodeck-browsers /tmp/duodeck-test/node_modules/.bin/playwright install chromium --only-shell
DUODECK_TEST_MODULES=/tmp/duodeck-test node engine/tools/test-dials.mjs
DUODECK_TEST_MODULES=/tmp/duodeck-test PLAYWRIGHT_BROWSERS_PATH=/tmp/duodeck-browsers node engine/tools/test-inspectors.mjs
```

The dial proof installs the checksum-verified catalogue **OBS Tools 0.3.2**
(`de.felitendo.obs-tools`, MIT), runs its unmodified native encoder against a
simulated OBS WebSocket service, and checks volume/mute operations plus rendered
feedback. The inspector proof loads the actual counter HTML/sdpi slider and OBS
Tools settings page in one headless browser, exercises settings in both
directions and real plugin messaging, and checks invalid tokens and traversal.
Counter sdpi components require network access to their upstream CDN. Both
scripts use temporary plugin/settings directories, ephemeral ports, and reap
their engine/plugin/browser processes. Neither runs Gradle or changes the app.

## Screen streaming (v1)

An authenticated phone can request a live video stream of the computer's main display over the existing
paired, encrypted WebSocket connection (macOS only in v1; other OSes omit `screen` from `engine.info`
and refuse `screen.start` with `unsupported_os`). Old phones ignore the new `engine.info` fields; new
phones check `engine.info.screen.version` before sending `screen.start`.

- **Capabilities (`engine.info`)**:
  - `permissions.screenRecording` (boolean): whether Screen Recording permission is currently granted
    (`CGPreflightScreenCaptureAccess` on macOS, sampled on a background thread so it never stalls the
    socket loop).
  - `screen`: `{ "version": 1, "codecs": ["h264"], "maxWidth": 1920, "maxHeight": 1200, "maxFps": 30 }`
    on macOS (`null` or absent where unsupported).

| Type | Direction | Payload |
|---|---|---|
| `screen.start` | phone → engine (request) | `{ "version": 1, "width": 1280, "height": 800, "fps": 30, "bitrateKbps": 4000, "codec": "h264", "cursor": "client" }` → `{ "streamId": "…", "streamGen": 1, "codec": "h264", "width": 1280, "height": 800, "fps": 30, "cursor": "client" }`. Width and height are clamped to even integers within `320..1920` × `200..1200`, `fps` within `5..30`, `bitrateKbps` within `500..12000`. Starting a new stream on a session replaces any previous stream for that session. `cursor` is optional: omit (or `"embedded"`) to keep the OS cursor in the captured video (old clients); pass `"client"` to hide the OS cursor in capture (`showsCursor = false`) and receive `screen.cursor` events instead. The engine echoes `"cursor": "client"` in the reply only when client cursor mode is active; old engines ignore the field and omit `"cursor"` from the reply, so the client falls back to the captured cursor. Capped at 1 active stream per device and 2 globally (`busy`). |
| `screen.stop` | phone → engine (request) | `{}` → `{ "stopped": true }`. Idempotent. Disconnecting or revoking the phone also stops the stream immediately. |
| `screen.keyframe` | phone → engine (request) | `{}` → `{ "requested": true }`. Asks the encoder to emit an H.264 IDR keyframe immediately (re-encoding the last captured frame if the display is static). |
| `screen.state` | engine → phone (event) | `{ "state": "streaming" \| "locked" \| "permission_required" \| "stopped" \| "error", "message": "optional" }`. Sent when stream state changes asynchronously (for example when the Mac locks or Screen Recording permission is revoked). |
| `screen.cursor` | engine → phone (event) | `{ "streamGen": 1, "x": 0.42, "y": 0.31, "visible": true }`. Sent only when `screen.start` negotiated `"cursor": "client"`. `x` and `y` are normalised `0..1` coordinates in the captured display (top-left origin); `visible` is `false` when the cursor is outside that display. Emitted when the cursor moves or its visibility changes (at most ~60 Hz), and repeated about every 0.5 s while it rests. Clients ignore events whose `streamGen` does not match the active stream. |

Error codes for `screen.start`: `unsupported_os`, `unsupported_version`, `unsupported_codec`,
`screen_recording_required`, `screen_locked`, `busy`, `stream_failed`. The macOS lock and login screens cannot
be captured by ScreenCaptureKit; when locked at start time the engine returns `screen_locked`, and if
locked mid-stream it stops capture and emits `screen.state` with `"state": "locked"`.

### Binary video frames

Video frames are sent as **WebSocket Binary messages** on the same TLS socket so frames avoid base64
and JSON overhead. Each binary message has a fixed 20-byte big-endian header followed by the encoded
H.264 Annex-B access unit:

| Offset | Size | Field | Meaning |
|---|---|---|---|
| `0` | 1 | `magic` | `0x44` (`'D'`) |
| `1` | 1 | `kind` | `0x01` (video frame, protocol v1) |
| `2` | 1 | `flags` | Bit `0` (`0x01`): keyframe (IDR); SPS and PPS NALUs are prepended in the payload |
| `3` | 1 | `codec` | `0x01` (H.264 Annex-B with `00 00 00 01` start codes) |
| `4` | 2 | `streamGen` | Stream generation (`u16` big-endian) matching `screen.start`'s `streamGen`; clients drop frames from older streams |
| `6` | 2 | `seq` | Wrapping per-stream frame sequence number (`u16` big-endian); a gap signals a dropped frame so the client waits for and requests a keyframe |
| `8` | 2 | `width` | Encoded frame width in pixels (`u16` big-endian) |
| `10` | 2 | `height` | Encoded frame height in pixels (`u16` big-endian) |
| `12` | 8 | `ptsUs` | Presentation timestamp in microseconds (`u64` big-endian) |
| `20` | N | `payload` | H.264 Annex-B NAL units (`00 00 00 01` prefixed). Keyframes carry SPS, PPS, and IDR slices. |

To keep latency low and never starve deck key or pointer events, video frames travel on a small
bounded queue per phone session. If the network backs up, non-keyframes are dropped and the engine
automatically requests a fresh keyframe once the queue clears.

The loopback desktop control socket (`/control`) also reports `"screenRecording": <bool>` in `status`
and accepts `{ "type": "screen-recording-prompt" }` to trigger macOS's Screen Recording permission
request from the engine process.

## Planned (not built yet)

| Area | Types |
|---|---|
| Profiles & pages | Not in the engine API: they live on the phone. |
| Pairing and desktop | Built: see Transport above and `engine/desktop/README.md`. |

The engine implements the Elgato Stream Deck SDK side (plugins connect to it on `127.0.0.1` exactly as they connect to Elgato's app) and translates between that and this API. The phone never speaks the Elgato protocol.

## Plugin socket

Plugins connect to a loopback-only port and register with the `-pluginUUID` argument the
engine passed at launch. That value is a random per-launch token, not the manifest UUID
(which is public), and the engine maps it back to the plugin. A connection that carries
an `Origin` header (a web page) is refused, and a registration with an unknown token
closes the socket. Plugins start with a minimal environment (`PATH`, `HOME`, locale,
temp dir and the like), not the engine's.
