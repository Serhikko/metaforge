# MetaForge — Shared Engineering Conventions

Everyone working on MetaForge follows these rules in every work session.

---

## 1. Workflow Rules
1. **Start of session:** Read `docs/HANDOFF.md`, `docs/DECISIONS.md`, `docs/CONVENTIONS.md`, and `docs/PLAN.md` (plus `git log -n 5`) before making edits. (`docs/PLAN_REVIEW.md` is archival and need not be read routinely.)
2. **Never undo a `LOCKED` ADR** in `docs/DECISIONS.md` without explicit approval from the project owner.
3. **End of a work session:**
   - Run all relevant checks (`cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test`, `tsc --noEmit`, `npm run build` once scaffolded).
   - Commit clean progress on the active branch (never leave broken uncommitted half-edits for whoever works next).
   - Check off completed items in `docs/PLAN.md`.
   - Overwrite `docs/HANDOFF.md` with exact state, commit hash, test results, and the single clearest next task.
4. **Only one work session writes to the working tree at a time**, to prevent collisions.

---

## 2. Security & Privacy Standards (Non-Negotiable)
- **Local & Offline:** Zero telemetry, zero analytics, zero outbound network calls from MetaForge's own code or page. The only permitted connection is WebView2's required diagnostic data (ADR-015), which is disclosed. Run `scripts/check-network.ps1` on release builds; it fails on anything else. Never claim "zero outbound" or "offline" (ADR-013).
- **No Shell Execution:** Never spawn `cmd.exe`, `powershell`, or `/bin/sh` to call ExifTool, qpdf or manipulate files. Launch ExifTool exclusively through `spawn_sidecar()` (`-config ""` first, `env_clear()` + minimal Windows env, `CREATE_NO_WINDOW`, kill-on-close Job Object, private empty CWD), and qpdf exclusively through `Qpdf::run` in `engines/pdf/qpdf.rs` (the same environment and job object plus a memory cap and a deadline; qpdf only ever sees MetaForge's private copies, passed by bare file name from the private temp folder, so no user path or user name reaches its arguments or messages).
- **Zero JS Path Trust:** File paths never cross JS → Rust IPC. All commands operate on Rust-minted 128-bit `FileId`s verified against file identity + size + mtime on every read/write. Every app command is declared via `AppManifest::commands` and capability-gated.
- **No WebView XSS Surface:** Ban `dangerouslySetInnerHTML` and `innerHTML` via ESLint. Keep script CSP strict (`script-src 'self'`), bundle fonts locally, cap/virtualize large metadata values, and render control/bidi characters visibly.
- **No Personal Data in Repo & Fixture Policy (`O13`):**
  - Never commit personal emails, phone numbers, real legal names, Windows usernames, machine names, API keys, or real university documents.
  - Commit **synthetic Office-authored fixtures** (Word, Excel, PowerPoint, plus LibreOffice) under `src-tauri/tests/fixtures/`, scrubbed with a documented sanitization checklist and verified by an automated CI grep test that checks unzipped fixture parts for any PII/username/machine-name strings.
- **Secrets & Git Hygiene (project owner's security rules, 2026-12-04):**
  - No secrets anywhere in the repository (code, config, docs, tests, commit messages) or in command lines and URLs; tools that need one read it from an environment variable and send it in a header. Never print a secret in full; shorten it to its first and last 4 characters.
  - Commits use the project owner's GitHub noreply address; check `git config user.email` before committing.
  - Stage named files only (no `git add -A` or `git add .`), and read `git status` and `git diff --cached` before every commit; never stage archives, key files, local settings or dumps.
  - Run `scripts/check-secrets.ps1` before every commit and push (CI runs it on every push). It scans every tracked text file for credentials, user-profile paths and email addresses, and checks that commits use a noreply address.
  - Every push is permanent, and public since 2026-12-08, when the repository was made public: rewriting history does not remove what was pushed. Changing the repository's visibility or settings, publishing a release, or deploying anything needs the project owner's explicit approval first; secret scanning, push protection, and Dependabot alerts and security updates stay on.
  - Release binaries are built in CI, ship with a `SHA256SUMS.txt` and build provenance, and must not contain local file or PDB paths. `.github/workflows/release.yml` builds them with `scripts/build-release.ps1`, which fails on such paths; publishing its draft release is the project owner's step. After a dependency changes, run `node scripts/gen-licences.mjs` (CI fails while `THIRD-PARTY-LICENSES.txt` is out of date).
  - CI pins every third-party action to a full commit SHA and keeps `permissions:` minimal.
  - MetaForge and its scripts never ask for elevation and never grant `Users` or `Everyone` write access to install folders; no unvalidated path ever reaches an elevated command.
- **Safe File Replacement:** Never mutate a user's original file directly. Stage edits to a same-volume temp file, verify payload/structural invariants, then commit via Save-as-Copy (default) or Windows `ReplaceFileW` (opt-in Overwrite). Record every staged temp file in the crash journal before creating it and, on startup, delete only what the journal lists (plus ExifTool's `*_exiftool_tmp` beside it); never delete anything in a user's folder by name pattern. Session Undo is out of v1 (no local backup store).

---

## 3. Code Quality, Pinning & Testing
- **Toolchain & Dependency Pinning (`S4`, `N7`):**
  - Pin Rust toolchain in `rust-toolchain.toml` (≥ 1.99 for `std::fs::set_times`).
  - Pin exact versions (`=x.y.z`) for security-critical dependencies: `tauri`, `zip` (`default-features = false`, deflate only), `lopdf`, and `quick-xml`.
  - Run `cargo-deny` (advisories + licenses) in GitHub Actions CI (`windows-latest`) from M1.
- **Rust (`src-tauri/`):**
  - Use `thiserror` for structured, user-friendly typed errors serialized cleanly to the frontend — never `.unwrap()` / `.expect()` on untrusted file input or external tool output.
  - Keep Tauri `commands/` thin, async (`spawn_blocking`), wrapped in `catch_unwind` at the engine boundary (any panic is treated as a bug to fix). Put all domain logic in pure, unit-testable `engines/` and `safety/` modules.
  - Run `cargo fmt --check`, `cargo clippy -- -D warnings`, and `cargo test` before every commit.
- **Frontend (`src/`):**
  - Strict TypeScript (`strict: true`); zero `any`.
  - Use per-engine TS DTOs + a thin display projection synchronized with Rust (`src/types/`). Never echo untouched timestamps back through JS `Date`.
  - Support Dark (default) and Light themes via CSS variables / shadcn tokens — never hardcode raw hex colors that break Light mode.
  - Run `tsc --noEmit` and `npm run build` before every commit.
- **Shift-Left Real-App Gates (`S5`):** Verify engine outputs with real Microsoft 365 automation / Open XML SDK in M3, `qpdf --check` + ExifTool in M4, and pixel/orientation + ExifTool checks in M5.

---

## 4. Honesty & Documentation Style
- Keep user-facing docs (`README.md`, UI copy, error messages) clear, direct, and jargon-free — accessible to students, lawyers, and everyday users.
- Never claim `"forensic"`, `"verified clean"`, `"wiped"` (for file deletion), or `"zero outbound"` unless backed by an automated test and matched to the exact technical truth (ADR-013).
- Keep internal technical docs concise and structured so they stay quick to read.
