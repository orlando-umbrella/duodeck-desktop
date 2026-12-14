# Contributing

Thanks for helping. This repository is the desktop side of DuoDeck: the Rust
engine, the macOS menu-bar app, packaging and the plugin catalogue. The phone
app is developed separately and is not part of this repository.

## Ground rules

- **Never copy code from GPL projects** (for example OpenDeck). Reading another
  project to understand how Stream Deck plugins behave is fine; implement from
  Elgato's public docs (<https://docs.elgato.com/streamdeck/sdk>). Contributions
  are accepted under Apache-2.0; by opening a pull request you confirm you wrote
  the change or have the right to submit it.
- Protocol changes go in [docs/PROTOCOL.md](docs/PROTOCOL.md) in the same pull
  request as the code.
- Keep the UI quiet: one accent colour, each label once.
- Never log or commit secrets, pairing codes or tokens.

## Build and test

```sh
cargo fmt --manifest-path engine/Cargo.toml --check
cargo clippy --manifest-path engine/Cargo.toml --all-targets --locked -- -D warnings
cargo test --manifest-path engine/Cargo.toml --locked
```

The macOS app builds with `./engine/desktop/build.sh` (needs Xcode command line
tools; see [engine/desktop/README.md](engine/desktop/README.md)). CI runs the
three Rust commands above on Linux, and builds the menu-bar app and runs `package.sh` (ad-hoc) on macOS, for every pull request.

## Adding a plugin to the catalogue

Edit `catalogue/catalogue.json` (schema: `catalogue/schema.json`). Every entry
needs a pinned download URL and its SHA-256, a licence, and a link to the source
repository. Do not embed images: run `catalogue/tools/resolve-icon-urls.mjs` to set `iconUrl`. The engine refuses an archive whose hash differs.
