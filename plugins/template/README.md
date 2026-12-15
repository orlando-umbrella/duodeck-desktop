# Template

Copy this folder to start a first-party plugin: rename the folder, the bundle (`<uuid>.sdPlugin`) and every UUID in
`manifest.json`, then edit `bin/plugin.js`. Plain Node 24, no `node_modules`.

The key it ships turns on and off. Its `DuoDeck` block declares three settings (text, toggle, enum), a glyph and an
`onoff` live face, so the phone draws its form and face with no phone release.
