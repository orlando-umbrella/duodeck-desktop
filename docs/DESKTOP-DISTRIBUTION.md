# Desktop distribution: one download, automatic updates

The macOS part is built and demonstrated locally (ad-hoc signed); official releases are signed with a Developer ID and notarized. Windows is a plan only.

## Recommendation

| Question | Choice | Why |
|---|---|---|
| What the user installs | One `DuoDeck.app` (menu-bar app) in a `.dmg` from the project's GitHub releases | Drag to Applications. No installer, no admin prompt, no root. |
| What is inside | App + Rust engine + Node 24 + Sparkle, all signed with the project's Developer ID | One signature chain, one notarization ticket, one version number. |
| How the engine runs | A launchd **login-item agent** registered through `SMAppService` | Starts at login with no UI, restarts after a crash, keeps serving the phone when the app is closed. |
| Updates | **Sparkle 2** (EdDSA-signed appcast, delta updates) | Industry standard for non-App-Store Mac apps. Covers the app, engine and Node in one atomic replace. |
| Where releases live | This repository's GitHub Releases (`orlando-umbrella/duodeck-desktop`) behind a feed URL on a domain the project owns | Free CDN, large files fine, no server to run. An owned redirect keeps the project free to move later. |
| Windows | MSIX through the Microsoft Store, with a signed-installer fallback | See [Windows](#windows-later). |

## What ships

```
DuoDeck.app
  Contents/
    MacOS/DuoDeck                      menu-bar app: pairing QR, phones, Start at login, Accessibility, updates, uninstall
    Library/LoginItems/DuoDeck Engine.app   helper app named "DuoDeck" (id com.duodeck.engine, app icon, no Dock icon): the one entry macOS lists under Accessibility
      Contents/MacOS/duodeck-engine     the Rust engine (the process that posts input events)
      Contents/MacOS/node               Node 24.24.0 for JS plugins (own signature + JIT entitlements), next to the engine
    Library/LaunchAgents/com.duodeck.engine.plist   the launchd job SMAppService registers
    Frameworks/Sparkle.framework       Sparkle 2.11.0 (XPC services removed: DuoDeck is not sandboxed)
    Resources/AppIcon.icns             converted from `engine/desktop/package/AppIcon.png`
```

Size: `.dmg` 49 MB, `.zip` 44 MB (Node is about 100 MB unpacked; the engine is a few MB).

Pinned downloads (SHA-256 checked by `package.sh`): Sparkle `2.11.0` and Node `24.24.0` (official tarballs from nodejs.org, arm64 and x64). Bump the version and hash in `engine/desktop/package.sh` to upgrade; a Node bump is a normal app update.

### Why a launch agent, not "the app spawns the engine"

The old arrangement tied the engine to the UI app: quit the app and the phone loses the deck. A launch agent fixes that and gives a clean update story:

- `RunAtLoad` starts the engine at login; `KeepAlive {SuccessfulExit: false}` restarts it after a crash (10 s throttle) but leaves it stopped after a clean exit, which is what **Quit DuoDeck** does.
- The engine now handles SIGTERM (what launchd sends) as well as Ctrl-C and reaps its plugins first.
- The agent runs `Contents/Library/LoginItems/DuoDeck Engine.app/Contents/MacOS/duodeck-engine --log` straight from the app bundle (`BundleProgram`), so there is no separate install step and the Login Items list shows "DuoDeck". `--log` makes the engine append its own output to `~/Library/Application Support/DuoDeck/Logs/engine.log`, because a launchd plist cannot expand `~`.
- The engine finds the bundled Node by itself (`Contents/MacOS/node` inside the helper app, next to the engine). `DUODECK_NODE` still overrides it, and `node` on `PATH` is the last fallback, so the dev workflow is unchanged.
- **Start at login** in the settings window turns the agent (and the menu-bar app's own login item) on or off. First run turns it on. If it is off, or macOS wants approval, the app starts the helper app through Launch Services instead of spawning the engine as its child, so macOS sees the same app either way. Tests and `build.sh` (`DUODECK_DATA_DIR`, `--spawn-engine`) still run the engine as a child process.
- After an update the helper on disk is new but launchd still holds the old process, so the app restarts the agent once per build (`kickstart -k`).

## Updates: Sparkle 2

How it works: the app embeds the project's EdDSA **public** key (`SUPublicEDKey`) and a feed URL (`SUFeedURL`). Every hour, as soon as a new GitHub release appears (below), and from the menu item **Check for Updates…**, Sparkle downloads `appcast.xml`, verifies each item's EdDSA signature against the key, downloads the zip (or a small delta from the installed version), replaces the app atomically and relaunches. macOS then runs the new engine because the app restarts the agent.

**Publishing a GitHub release is the signal.** Every 15 minutes (with a little jitter), after launch and after the Mac wakes up, the app sends one `HEAD` request to `https://github.com/orlando-umbrella/duodeck-desktop/releases/latest/download/appcast.xml` and does not follow the redirect. GitHub answers `302` with the newest tag in `Location` (`…/releases/download/v0.1.10/appcast.xml`). A tag newer than the running version starts a Sparkle check, once per tag. The tag is only a hint: anything but `vX.Y.Z` at exactly that address is ignored, and Sparkle still reads the feed and verifies the download, so a false tag can cause a check and nothing else. Errors double the wait, up to four hours. The request carries no cookies and nothing about the Mac, and is sent only while **Update automatically** is on. Sparkle's hourly schedule (`SUScheduledCheckInterval`, its minimum) is the fallback. So upload every asset before publishing the release, `appcast.xml` included, and tag it `vX.Y.Z`.

**Installing by itself.** Updates download in the background by default (`SUAutomaticallyUpdate` and `SUEnableAutomaticChecks` in `Info.plist`). A menu-bar app hardly ever quits, so the app does not leave a downloaded update for then: it holds it and installs it at the first quiet moment.

| | Waits for |
|---|---|
| Always | no key, pointer button or modifier held on a phone; no plugin install in progress; no pairing code showing |
| Normally | also 5 minutes without a press, dial, pointer or key input from a phone, and no DuoDeck window, dialog or menu open |
| After 24 hours of waiting | 60 seconds without input |
| Urgent, **Install now**, or **Update now** on the phone | 10 seconds without input |

Use of the Mac's own keyboard and mouse does not count: the app has no window open and the restart does not take the focus. The engine reports the phones' activity on every status poll (`engine/src/activity.rs`); the decision is `installBlocker` in `engine/desktop/UpdateState.swift`, tested in CI. The app then relaunches into the menu bar without opening its window, restarts the engine, and the phones reconnect. The settings window says "Update ready, installs when idle" (with **Install now**) while an update waits, and "Updated to 0.1.11 today" for a week afterwards. If DuoDeck quits first, Sparkle installs the update then.

An update that does not verify, unpack or install leaves the running version in place, and that build is not tried again by itself for 24 hours; a newer build is. If replacing the app fails after it quit, the old one is opened again after two minutes.

**Update automatically** in the settings window turns all of this off: Sparkle then checks once a day and asks before installing. The choice is kept in Sparkle's user defaults across updates. On first launch the toggle carries a one-line recommendation to leave it on; when it is off it explains why it matters ("New buttons and fixes arrive through updates. Keep this on to get them automatically."). The app reports the choice to the engine, and the phone shows a one-time tip when it is off.

**Minimum and urgent releases.** A normal release needs nothing but the GitHub release. The signed catalogue (below) may also carry `"engine": { "latest": "0.1.5", "minimum": "0.1.4", "urgent": false }`; use it only to set `minimum` or `urgent`, after the release is out. The engine refreshes the catalogue every 15 minutes and relays the block to the app. `urgent: true`, or an app older than `minimum`, installs at the first 10-second gap in the input, and with auto-update off Sparkle shows the update even if the user skipped it before. Below `minimum` the phone also says "Update DuoDeck on your Mac". `"app": { "minimumBuild": 1010 }` makes phones older than that build suggest an App Store / TestFlight update (the phone cannot update itself). Both blocks are read only from the Ed25519-signed catalogue, so nobody else can push an update; Sparkle still verifies every download against `SUPublicEDKey`.

New buttons do not need an app update at all: they ship as first-party plugins through the signed catalogue (below).

| Alternative | Verdict |
|---|---|
| Sparkle vs a custom updater | Custom means writing signature verification, atomic replace, rollback, relaunch, deltas and an update UI, and keeping them secure. Sparkle is the maintained answer for this exact case. **Sparkle.** |
| Mac App Store | Not allowed: it forbids a helper that runs downloaded plugins and posts input events outside the sandbox. |
| Homebrew cask only | Fine as an extra channel later (`auto_updates true`), not as the main one: most users do not use brew. |
| `.dmg` vs `.pkg` | A pkg runs as an installer, needs an admin prompt and installs scripts; nothing here needs that. The dmg is a drag install. Sparkle updates use the zip, so the dmg is only for the first install. **DMG.** |

### Verified locally (2026-12-13, ad-hoc signed, throwaway key)

`engine/desktop/update-demo.sh` builds 0.1.0 and 0.1.1, builds an appcast with `generate_appcast`, serves it from `127.0.0.1:8099`, installs 0.1.0 into `~/Applications`, and lets the app update itself:

```
appcast: DuoDeck-0.1.0.zip, DuoDeck-0.1.1.zip, DuoDeck2-1.delta, appcast.xml
installed 0.1.0   engine pid before update: 63217
installed version after update: 0.1.1   engine pid after update: 63455
server log: GET /appcast.xml 200, GET /DuoDeck2-1.delta 200   (the delta, not the full zip)
PASS
```

It then runs the app's own uninstall (below) and leaves nothing behind.

## Release pipeline

All scripts are in `engine/desktop/`. Nothing here publishes anything.

```sh
# 1. One-time: Sparkle signing key (stored in the login keychain; export a copy for CI/backup)
engine/target/pkg-cache/sparkle/x/bin/generate_keys            # prints SUPublicEDKey
engine/target/pkg-cache/sparkle/x/bin/generate_keys -x <sparkle-key-file>

# 2. Build, sign, notarize, staple, make the dmg and the update zip
engine/desktop/package.sh --version 1.0.0 --build 12 --sign developer-id --notarize \
    --public-key <SUPublicEDKey> --feed-url https://updates.<project-domain>/appcast.xml
#    -> engine/target/dist/{DuoDeck.app, DuoDeck-1.0.0.dmg, DuoDeck-1.0.0.zip}

# 3. Appcast: put every released zip in one folder, then
engine/desktop/appcast.sh <folder> https://github.com/orlando-umbrella/duodeck-desktop/releases/download/v1.0.0/ <sparkle-key-file>
#    -> appcast.xml + .delta files next to the zips

# 4. Publish (by hand or CI): upload dmg, zip, deltas and appcast.xml to a draft GitHub release tagged v1.0.0, then
#    publish it. Macs notice within about 15 minutes; there is no other step.
```

- `--build` must increase on every release (Sparkle compares `CFBundleVersion`).
- `package.sh --universal` builds arm64 + x86_64 (needs `rustup target add x86_64-apple-darwin`). Not exercised yet; the default is Apple silicon only.
- Signing inside out: Sparkle's Autoupdate, Updater.app and framework, then `node` (with `engine/desktop/package/node.entitlements`: JIT, unsigned executable memory, and disable library validation so plugins can load their own native `.node` addons), then the engine (with `engine/desktop/package/engine.entitlements`: Apple Events, so macOS can ask for Automation), then the app, all with the hardened runtime. Ad-hoc builds skip the hardened runtime because library validation rejects ad-hoc frameworks.
- Notarization uses `notarytool` with an App Store Connect API key. `package.sh` reads `ASC_KEY_PATH`, `ASC_KEY_ID` and `ASC_ISSUER_ID` from the dotenv file named by `DUODECK_ASC_ENV`, inside a subshell, and never prints them. The app is submitted and stapled first, then the dmg is built from the stapled app, signed, submitted and stapled.
- `build.sh` stays the quick dev build (debug engine, ad-hoc, child-process engine, `--screenshot` hook).

### Plugin catalogue releases

The engine reads the plugin catalogue from GitHub Pages of this repository, signed with an Ed25519 key that only the release Mac holds (docs/PROTOCOL.md, "Plugin management surface"). Publishing a new first-party button (plugins/README.md) or a catalogue change needs no engine or app release:

```sh
# One-time: create the signing key in the login keychain ("DuoDeck catalogue signing key"); prints only the public key.
tools/sign-catalogue --generate
#   -> pin that public key as PUBLIC_KEY in engine/src/install/remote.rs (one engine release turns remote catalogues on)

# Each catalogue release:
#   1. new plugin: upload the archive the Plugins workflow packed to a GitHub release of this repository;
#      add its entry to catalogue/catalogue.json with download.url, sha256 and sizeBytes from the workflow output
#   2. bump "updatedAt" in catalogue/catalogue.json (UTC, 2026-12-15T10:00:00Z form; engines refuse anything not newer)
tools/sign-catalogue
#   -> docs/catalogue/catalogue.json + catalogue.json.sig (refuses an updatedAt that is not newer than the published one,
#      and a key that is not the one pinned in the engine)
#   3. commit catalogue/ and docs/catalogue/ in one PR and merge: Pages serves it; engines and phones pick it up within 15 minutes
```

- The tool never prints the private key; `--public-key` prints the public half. Back up the keychain item (a password manager), never commit it: a lost key needs an engine release to pin a new one, and engines keep using their last good catalogue meanwhile.
- `catalogue/catalogue.json` is also the copy built into each engine release, so a fresh install with no network still has a catalogue.
- `tools/sign-catalogue --self-test` (CI) signs with a throwaway key and checks the signature; it touches no keychain.

### Hosting the updates

Recommended: **GitHub Releases of this repository** (`orlando-umbrella/duodeck-desktop`). Free, global CDN, no size problem, and deltas are just more assets. Update checks fetch `https://github.com/orlando-umbrella/duodeck-desktop/releases/latest/download/appcast.xml`, which redirects to the newest release's `appcast.xml` (each release uploads the full appcast).

`SUFeedURL` is baked into every shipped app, so point it at a URL **the project owns** (for example `https://updates.<project-domain>/appcast.xml`) that redirects to GitHub today. Then moving hosts later needs no app update. The build default is the GitHub URL directly until a domain is chosen.

Alternative: self-hosted static files. It works the same, but then the project pays the bandwidth (about 50 MB per install, deltas are small) and its uptime is the update path.

## First run

1. Open `DuoDeck.app` from Applications. Notarized and stapled, so no Gatekeeper warning.
2. The app registers the engine agent. macOS shows its "item added" notice; the item appears under System Settings → General → Login Items & Extensions as **DuoDeck**. If approval is required the app opens that pane and meanwhile starts the engine's helper app itself.
3. The window shows the pairing QR. The phone scans it and confirms the code.
4. **Accessibility** (needed for keyboard actions): macOS keys this permission to the process that posts the events, so there is exactly **one** entry, **DuoDeck** (the helper app, `com.duodeck.engine`); the menu-bar app never asks for it. The first time the engine is up without access the app shows macOS's prompt once; afterwards the row shows **Fix permissions**, which asks again and opens the pane. The grant survives updates because macOS matches the helper's signature identifier (`com.duodeck.engine`) and the Developer ID, and both stay the same when Sparkle replaces the app. Older builds ran the engine as a bare binary and, when started by the app, as a child of it, so people could end up with two similarly named entries; the first launch of this version clears the app's stray one (`tccutil reset Accessibility com.duodeck.desktop`).
   A grant normally shows up within seconds. If the running engine still does not see it (a fresh process of the engine does, or macOS reports that the Accessibility list changed after the prompt), the app restarts the engine once by itself; if that does not help, it offers **Restart DuoDeck**. If it is still off after that, **Fix permissions** clears the entry (`tccutil reset Accessibility com.duodeck.engine`) and asks again.
5. **Local network**: the app and the engine both carry `NSLocalNetworkUsageDescription` and `NSBonjourServices` (`_duodeck._tcp`), so macOS can ask once when the engine first advertises and accepts the phone.

Steps 4 and 5 depend on macOS prompts; check them on a clean Mac with the notarized build.

## Uninstall

Menu bar → **Uninstall DuoDeck…** (or `DuoDeck --uninstall [--remove-data]`): stops the engine, unregisters the agent and the login item, resets the Accessibility entries (`tccutil`), optionally deletes `~/Library/Application Support/DuoDeck` (pairing, installed plugins, logs), clears the app's preferences and moves the app to the Trash. Profiles live on the phone, so nothing there is lost. Dragging the app to the Trash by hand skips these steps, so the engine keeps running until restart and its login-item entry may linger (not tested); point people to the menu item.

## Windows

What is built (CI proves each on a GitHub-hosted Windows runner, free for this public repository; see `.github/workflows/windows.yml`):

- **Engine**: the same Rust engine, data in `%LOCALAPPDATA%\DuoDeck`, pointer, keyboard, hotkey, paste, media keys and open link through `SendInput` and the clipboard (docs/PROTOCOL.md, "On Windows").
- **Tray app** (`windows/`, Rust): tray icon, a WebView2 window with the pairing QR, code-pairing requests and the paired phones, start at login (Run key when unpackaged, the package's startup task when installed), show logs, quit. It starts the engine hidden, talks to it only through the loopback control endpoint, and stops it with `quit`.
- **Package** (`windows/package/package.ps1`): `DuoDeck.msix` with the tray app, the engine and Node 24 (pinned, SHA-256 checked) as full-trust components, a startup task, and a firewall rule for the engine on private networks. `-TestSign` signs it with a throwaway certificate for testing.

```powershell
windows\package\package.ps1 -Version 1.0.0.0 -IdentityName <Partner Center name> -Publisher "<Partner Center publisher>" -PublisherDisplayName <name>
```

- **Store:** free individual registration, and the **Store signs the package** (no certificate to buy). Updates come through the Store automatically. Upload the unsigned `.msix` from the manual **Windows release** workflow (it builds and attaches the file; it never submits anything). The Partner Center gives the three identity values the script takes.
- **Policy risk to check before submitting:** Microsoft Store Policy 10.2.2 (v7.20) says a product "must not attempt to fundamentally change or extend its described functionality or introduce features or functionality that are in violation of Store Policies through any form of dynamic inclusion of code", with the example of downloading a remote script and executing it "in a manner that is not consistent with the described functionality". DuoDeck's described purpose is running Stream Deck plugins, so a plugin that does what the listing says is consistent; the risk is a reviewer reading "installs and runs third-party code" as dynamic code. Mitigations: say it plainly in the listing and certification notes, keep the curated [catalogue](../catalogue/), show what a plugin may do before install. Ask Microsoft through the Partner Center pre-submission channel before investing.
- **Fallback if the Store says no:** a signed MSIX or MSI served from the project's site (code signing through Azure Artifact Signing, formerly Trusted Signing, a few dollars a month; verify current price and eligibility) with `.appinstaller` auto-update for MSIX. Not built.
- Also built: the installed-apps list (Start menu), volume and brightness dials, CPU, memory, disk, battery, network and now-playing tiles, and Windows names in the hotkey form.
- **Not built yet:** screen streaming (Windows Graphics Capture), Shortcuts (no Windows equivalent), the scrub dial, appearance and lock/sleep keys, now-playing artwork, ask-first startup (needs the packaged-app `StartupTask` API), ARM64 packages, the direct-download updater.
- **Never run on a real PC yet:** pairing with a phone over the LAN, input into real applications, the tray on a real desktop, a Store install, and volume, brightness, battery and now-playing readings on real hardware (CI proves the counters and the media-session script run and that missing audio or a missing panel fail cleanly; it does not prove the numbers match a real machine). CI proves the program starts, pairs headlessly, installs from the package and registers its firewall rules on a Windows Server runner, which is not a person's desktop.

## Release checklist (maintainers)

| Item | Why | Step |
|---|---|---|
| Developer ID key access | The first `codesign` call can wait for a Keychain "Always Allow" dialog, so a headless run hangs. | Run `engine/desktop/package.sh --sign developer-id ...` once at the Mac's screen and click **Always Allow**, or use a dedicated release keychain unlocked by the release script. |
| Sparkle key | Losing the private key means users cannot be updated without a re-download. | Run `generate_keys` (step 1 above) and keep the exported file in a password manager. Never commit it. |
| Catalogue key | Losing it means an engine release before the catalogue can change again. | Run `tools/sign-catalogue --generate` once, pin the printed key in `engine/src/install/remote.rs`, back the keychain item up. Never commit it. |
| Feed domain | The URL is baked into every build. | Decide the domain before the first public release. |
| Permission prompts | They need a GUI click. | Install the notarized dmg on a Mac that never ran DuoDeck and follow First run. |
