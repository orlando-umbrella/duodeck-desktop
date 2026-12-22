# DuoDeck for Windows

The tray app (`duodeck-tray`) and the MSIX package. The engine itself is `../engine` and builds for Windows unchanged.

```powershell
cargo test --locked --manifest-path ..\engine\Cargo.toml     # engine tests on Windows
cargo test --locked                                           # tray app tests
package\package.ps1 -TestSign                                 # DuoDeck-0.1.0.0.msix, test-signed (needs the Windows SDK and Rust)
```

CI (`.github/workflows/windows.yml`) runs all of this on `windows-latest`, plus: the engine started and stopped through its control endpoint (`engine/tools/windows-smoke.mjs`), the tray app's headless `--check`, the tray window started on the runner, and an install, start and removal of the test-signed package.

Command line of the tray app: `--show` opens the window at start, `--data-dir DIR`, `--engine PATH`, `--check [--out FILE]` (start the engine, mint a pairing link, stop it, exit 0 when all of that worked).

Data lives in `%LOCALAPPDATA%\DuoDeck` (`Logs\engine.log`, `Logs\tray.log`, `security.log`). Packaged installs see the same path, redirected by Windows into the package's private folder.
