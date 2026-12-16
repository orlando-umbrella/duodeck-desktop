# First-party plugins

New buttons ship as plugins in this folder, not as engine or app releases. Each one is an ordinary Elgato SDK plugin
(`plugins/<name>/<uuid>.sdPlugin`) that runs on the computer. Its manifest's `DuoDeck` block declares its settings, glyph
and live face as data, so the phone draws a native form and face for it without an update (docs/PROTOCOL.md, "Declared
settings and faces"). Code only ever runs on the computer; the phone renders data.

Start from [`template/`](template/): plain Node 24 with no dependencies.

## Shipping one

1. Add `plugins/<name>/<uuid>.sdPlugin` (the folder name is the manifest `UUID`). `cargo test` in `engine/` loads it the
   way an installed bundle is loaded and fails on a bad manifest or `DuoDeck` block.
2. Open a PR. The **Plugins** workflow starts each plugin against a local fake socket and requires it to register (`plugins/smoke.mjs`, run by `pack.sh`), then packs every bundle and prints each archive's SHA-256 and size (job summary,
   artifact `streamDeckPlugins`). Packing is deterministic: the same source gives the same hash.
3. A reviewer works through the checklist below against the exact files in the PR.
4. After merge, a maintainer uploads the archive to a release, adds the catalogue entry (`download.url`, `sha256`,
   `sizeBytes`), bumps `updatedAt` and signs the catalogue (docs/DESKTOP-DISTRIBUTION.md, "Plugin catalogue releases").
   Engines pick it up within 15 minutes.

## Review checklist

From docs/REQUEST-POLICY.md. Every box must hold for the pinned version; an update is reviewed again.

- [ ] It is something we would build: nothing on the policy's never-built list (harm to other people, security abuse,
      cheating and fraud, illegal or dangerous content, privacy).
- [ ] Readable source only: no obfuscated or minified-only code, no `node_modules`, no bundled binaries we cannot read.
- [ ] No code downloaded or evaluated at run time (`eval`, `new Function`, remote `import`, fetched scripts).
- [ ] No network calls beyond what the feature needs, to hosts named in the PR; no telemetry or analytics.
- [ ] No reading of files, keychains, clipboard or keystrokes beyond what the feature needs; no privilege escalation.
- [ ] Device control that could hurt people or property (locks, alarms, garage doors, heaters) asks for a confirmation
      and is never a one-tap toggle.
- [ ] Nobody's data leaves the computer unless they asked for it.
- [ ] The `DuoDeck` block matches what the code reads (setting keys and value types) and its `Live` kind matches what it
      sends (`setFeedback` for `level`, `onoff`, `text`; `setImage` for `image`), and the plain reading is sent next to any richer face field.
- [ ] Licence: Apache-2.0 like this repository; nothing copied from GPL projects.
