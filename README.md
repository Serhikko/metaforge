# MetaForge

A Windows desktop app for inspecting and cleaning file metadata in Office documents, PDFs and media files, locally on your computer.

**Status:** early development (milestone M1: scaffold and security skeleton). It registers files but does not inspect or change them yet. See [docs/PLAN.md](docs/PLAN.md) for the roadmap.

## Privacy and network

MetaForge reads and changes your files only on this computer. It has no account, no telemetry, no update check and no upload feature, and its window is locked down so it cannot load anything from the internet.

The window is drawn by Microsoft Edge WebView2, a Windows component that many apps share. MetaForge switches off WebView2's optional background connections, but WebView2 still sends Microsoft its own required diagnostic data, which Microsoft says apps cannot turn off. Microsoft describes that data in [Data and privacy in WebView2](https://learn.microsoft.com/microsoft-edge/webview2/concepts/data-privacy). Windows lets you limit it to the required minimum under **Settings > Privacy & security > Diagnostics & feedback**.

If WebView2 crashes, its crash report stays on your computer. MetaForge starts WebView2 with its `IsCustomCrashReportingEnabled` option, which stops WebView2 from sending crash reports to Microsoft; the reports are kept in MetaForge's data folder, under `%LOCALAPPDATA%\org.metaforge.desktop\EBWebView\Crashpad`. A crash of MetaForge's own process is handled by Windows Error Reporting, as for any other program, following your Windows settings.

`scripts/check-network.ps1` checks this on a built app: it fails if anything other than that one WebView2 diagnostic connection leaves the app. `scripts/check-webview-environment.ps1` checks that WebView2 runs with its crash-report uploads turned off.

## Develop

Requirements: Windows 10/11, [Rust via rustup](https://rustup.rs/) (the pinned toolchain in `rust-toolchain.toml` installs automatically), Visual Studio Build Tools with the C++ workload, Node.js 24.

```powershell
npm ci
pwsh -File scripts/fetch-exiftool.ps1   # pinned ExifTool, SHA-256 verified, into src-tauri/resources/exiftool/
pwsh -File scripts/fetch-qpdf.ps1       # pinned qpdf and its licence texts, SHA-256 verified, into src-tauri/resources/qpdf/
npm run tauri dev
```

Checks (the same as CI):

```powershell
npm run lint; npm run build
cd src-tauri; cargo fmt --check; cargo clippy --all-targets -- -D warnings; cargo test
```

Project documents: [docs/HANDOFF.md](docs/HANDOFF.md) (current state), [docs/DECISIONS.md](docs/DECISIONS.md) (architecture decisions), [docs/CONVENTIONS.md](docs/CONVENTIONS.md) (security and code rules).

## Licence

MIT (see [LICENSE](LICENSE)). Bundled third-party components are listed in [THIRD-PARTY-NOTICES](THIRD-PARTY-NOTICES).
