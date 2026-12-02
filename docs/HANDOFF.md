# Session Handoff

- **Last updated:** 2026-12-02
- **Current Milestone:** M1 — complete (exit gate passed, CI green on GitHub). Next: **M2 — Safety Layer & Timestamp Rule Engine**.
- **History:** the repository history starts with a single commit (2026-12-02) containing the planning documents, the plan review and M1. Branch `main`, private GitHub repository (`origin`).

## State
- Toolchain installed this session: rustup 1.29.3 (winget, per-user), Rust 1.100.1 pinned in `rust-toolchain.toml`. MSVC Build Tools 2022 / VS 2026 / Windows SDK 10.0.26100 were already present. cargo-deny 0.22.2 installed locally.
- ExifTool 13.64 fetched and SHA-256-verified by `scripts/fetch-exiftool.ps1` into gitignored `src-tauri/resources/exiftool/` (re-run it on a fresh clone; CI runs it).
- Stack pins: tauri 2.13.0, tauri-build 2.8.0, tauri-plugin-dialog 2.9.0, @tauri-apps/cli 2.13.0, React 19.3.1, TypeScript 6.0.3 (7.x is outside typescript-eslint's range), Vite 8.4.1, Tailwind 4.3.5, ESLint 10.16.0.
- Local checks, all passing: `npm run lint`, `npm run build` (includes `tsc --noEmit` for both tsconfigs), `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked` (31 tests), `cargo deny --locked check`.

## What M1 built (where to look)
- **IPC contract (ADR-009):** `src-tauri/src/registry.rs` (random 128-bit `FileId`; snapshot = volume + file id + size + mtime + NTFS change time; `verify()` before any use; re-adding a file refreshes its entry), `ingest.rs`, `commands.rs` (5 commands, none takes a path), `build.rs` (`AppManifest::commands`), `capabilities/main.json` (only those commands + event listen/unlisten).
- **Webview hardening:** `window.rs` (window built in Rust: navigation guard for the served scheme only, new windows denied, downloads cancelled, native drag-drop ingress), `tauri.conf.json` (strict CSP, `freezePrototype`, `incognito`, `withGlobalTauri: false`, WebView2 background-networking switches with wry's defaults kept).
- **Sidecar (ADR-007):** `engines/exiftool/sidecar.rs` (`spawn_sidecar()`: `-config ""` first, cleared env with `PERL5LIB`/`PERLLIB`/`PERL5OPT` pinned empty, private cwd/temp, `CREATE_NO_WINDOW`, kill-on-close job object), `probe.rs` (startup `-ver`), `mod.rs` (ASCII short-path launch).
- **Guard rails:** `security_audit.rs` unit tests fail the build if the capability, command list, CSP, browser flags or download/navigation guards drift.
- **Scripts:** `scripts/check-webview.ps1` (18 runtime checks on a built app: CSP, IPC rejection, navigation), `scripts/check-network.ps1` (network gate: NetLog + TCP/UDP, only the ADR-015 connection allowed), `scripts/fetch-exiftool.ps1`. Run both checks on every release build.
- **Frontend:** minimal M1 shell (`src/`), typed IPC (`src/lib/ipc.ts`, `src/types/ipc.ts`), `visibleText()` marks invisible/bidi characters by Unicode property.

## Exit gate status (PLAN §8 M1)
1. Done: `tauri dev` boots, the probe reports ExifTool 13.64, resources are copied next to the debug exe, and the release build passes `check-webview.ps1` 18/18.
2. Done (decided by the project owner, **ADR-015**): the app and its page make no requests, and WebView2's optional background networking is off. The one remaining HTTPS connection from the WebView2 browser process (required diagnostic data, not app-controllable) is an accepted, disclosed exception (README "Privacy and network" section and the app footer). `scripts/check-network.ps1` now combines a WebView2 NetLog with process-tree TCP/UDP sampling and fails on anything else. It passes on the release build, and failed as intended when the engine was forced to fetch `example.com` with CSP bypassed.
3. Done: CI is green on GitHub (`windows-latest`, about 7 minutes with a cold cache). The first attempt failed only at `cargo deny`, because crates.io had yanked `pin-project-lite` 0.2.18 after the lockfile was made; the lockfile now pins 0.2.19. Expect the same kind of failure whenever a locked crate is yanked: run `cargo update -p <crate>` and re-run the checks.

## Notes for the next work session
- `cargo` is not on PATH in new shells until the shell is restarted. Use `$env:USERPROFILE\.cargo\bin` explicitly.
- WebView2 keeps an `EBWebView` folder in `%LOCALAPPDATA%\org.metaforge.desktop` even in incognito mode (browser component data, not page data). Incognito also means `localStorage` is gone on every launch, so the theme toggle doesn't persist yet (M6).
- The bundled ExifTool launcher fails from non-ANSI folder paths. MetaForge now launches it via 8.3 short names; volumes without short names get a clear error. M5 must pass file names through a UTF-8 argfile, never argv.
- Deferred review items are filed in PLAN §8 under M5, M6 and M7, each marked "(from M1)".

## Exact Next Step (M2)
Implement `safety/replace.rs` and `safety/staging.rs` plus `engines/timestamps/` per PLAN §5.4–5.5 and the M2 checklist. Turn the `scripts/labs/ntfs-lab.ps1` matrix (ReplaceFileW vs MoveFileEx, read-only, hard links, tunnelling, 100 ns round-trip) into Rust integration tests, each test in its own fresh directory (tunnelling). Re-check identity on the opened handle, not just through `registry.verify()` (see the registry module docs).
