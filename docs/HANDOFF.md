# Session Handoff

- **Last updated:** 2026-12-02
- **Current Milestone:** M2 — complete (all local checks and NTFS integration tests passing). Next: **M3 — Native OOXML Engine (`.docx`, `.xlsx`, `.pptx`) + Real Office Gate**.
- **Branch:** `main` (private GitHub repository `origin`).

## State
- Toolchain: Rust `1.100.1` (`rust-toolchain.toml`), Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64` (SHA-256 verified in `src-tauri/resources/exiftool/`).
- Dependencies unchanged (`Cargo.lock` untouched — only enabled `Win32_System_Time` feature on already-locked `windows-sys 0.61`).
- Local checks, all passing:
  - `npm run lint` (ESLint, including DOM-sink bans)
  - `npm run build` (`tsc --noEmit` for both tsconfigs + Vite build)
  - `cargo fmt --check`
  - `cargo clippy --all-targets --locked -- -D warnings`
  - `cargo test --locked` (**57 tests**: 46 unit tests + 11 NTFS integration tests in `src-tauri/tests/m2_ntfs_safety.rs`)
  - `cargo deny --locked check` (`advisories ok, bans ok, licenses ok, sources ok`)

## What M2 built (where to look)
- **Win32 platform layer (`src-tauri/src/platform/windows.rs`, Unix stubs in `unix.rs`):**
  - `open_read_no_atime()` using `FILE_READ_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES` + full sharing + `SetFileTime` `(-1, -1)` sentinel (falls back cleanly on restricted shares).
  - `read_basic_times()` (all 4 NTFS timestamps at 100 ns precision), `read_attributes_info()` (read-only, hidden, system, hard-link count, OneDrive cloud placeholder flags), `set_os_timestamps()` (via `FILE_WRITE_ATTRIBUTES`, works on read-only files, rejects zero/negative FILETIME).
  - `replace_file_w()`, `move_file_ex_replace()`, `read_dacl_descriptor()`/`write_dacl_descriptor()`, `read_file_attributes()`/`write_file_attributes()`, `read_zone_identifier()`/`write_zone_identifier()` (capped at 64 KB).
  - `volume_filesystem()` (`GetVolumePathNameW` + `GetVolumeInformationW`), `available_disk_space()` (`GetDiskFreeSpaceExW`), `is_protected_user_folder()` (Controlled Folder Access heuristic).
  - `utc_to_local_historical()` / `local_to_utc_historical()` via Win32 `DYNAMIC_TIME_ZONE_INFORMATION` + `SystemTimeToTzSpecificLocalTimeEx` / `TzSpecificLocalTimeToSystemTimeEx` (N11).
- **Registry handle-level verification (`src-tauri/src/registry.rs`):**
  - Added `lookup()`, `open_verified(id, allow_cloud_recall)` (checks cloud placeholder before opening data, opens no-atime, verifies `Snapshot` on the opened handle itself), and `refresh_after_save()`.
- **Safety layer (`src-tauri/src/safety/`):**
  - `staging.rs`: `StagedFile` RAII guard (free-space pre-check + 1 MiB headroom, `create_new` temp file, `verify_with()` pre-replace hook, auto-deletes on drop unless disarmed), `sweep_orphan_temps()` (wired into `lib.rs` startup).
  - `replace.rs`: `MarkOfTheWeb` parser/reader, `SaveMode` (`Copy`, `CopyToPath`, `OverwriteInPlace` requiring `confirmed_irreversible: true`), suffix validation & non-clobbering copy path derivation (`_clean`, `_clean_2`, ...), atomic Save-as-Copy with `Zone.Identifier` carry, `ReplaceFileW` in-place save with `MoveFileExW` DACL/attrs/ADS/Created fallback, RAII Read-Only clear/restore guard, hard-link warning, and strictly post-placement `set_os_timestamps()`.
- **3-layer Timestamp Engine (`src-tauri/src/engines/timestamps/`):**
  - `typed_time.rs`: lossless `TypedTime` (`Instant` / `Local` / `WithOffset`, serialized as ISO-8601 strings for IPC), `TimestampIntent`, minute/second truncation, sentinel checks.
  - `precision.rs`: per-producer precision table (Word = minute, Excel/PPT/PDF/EXIF = second, ZIP/FAT32 = 2s, exFAT = 10 ms, NTFS/ReFS = 100 ns) and coarser-precision comparison.
  - `rules.rs`: table-tested 10-rule plain-English explanation analyzer (`Info` / `Notable` / `Anomaly`), exempting QuickTime from naive cross-layer skew rules and treating Office `1980-01-01` ZIP stamps as standard.
  - `mod.rs`: `read_os_timestamps()`, `build_timestamp_report()`, `apply_os_timestamps()`, and `detect_cloud_sync()` (OneDrive / Dropbox / Google Drive / iCloud Drive).
- **M1 follow-up fixes included:**
  - `src/lib/visible-text.ts`: early-stop once `maxLength` is reached (prevents O(n) freeze on multi-MB metadata values, W2) and bounded `hasHiddenCharacters` scan.
  - `src/hooks/useFiles.ts`: removes `checks[id]` on `forgetFile` and guards initial load `.catch` on unmount.
  - `src-tauri/src/window.rs`: switched drag-drop ingest from raw `std::thread::spawn` to `tauri::async_runtime::spawn_blocking`.
- **Integration test suite (`src-tauri/tests/m2_ntfs_safety.rs`):**
  - 11 isolated-directory NTFS & rule-engine tests covering `ReplaceFileW` preserving Created + explicit `BUILTIN\Guests` ACE + `Zone.Identifier` + Hidden (contrasted against raw `MoveFileExW`), Read-Only guard/restore, hard-link warning, Save-as-Copy auto-increment + MOTW carry, abort/verification temp cleanup, orphan sweep, 100 ns round-trip + zero-FILETIME rejection + ChangeTime check, 200 KB no-atime read via `open_verified`, tunnelling isolation, and rule-table cases.

## Exact Next Step (M3 — Native OOXML Engine)
1. Read `docs/HANDOFF.md`, `docs/DECISIONS.md` (`ADR-003`, `ADR-011`, `ADR-013`), `docs/CONVENTIONS.md`, and `docs/PLAN.md` (§4 routing table, §5.1 OOXML spec & preset table, §8 M3).
2. Add exact-pinned `zip` (`default-features = false`, deflate only — no `time`, no encryption, no legacy codecs) and `quick-xml` to `src-tauri/Cargo.toml` and verify `cargo deny --locked check`.
3. Implement `src-tauri/src/engines/ooxml/`:
   - Strict ZIP central-directory pre-validator (`O3`, `O6`), counting-reader byte budgets (`O7`: 256 MB/XML part, 1 GB total, 10,000 entries), `raw_copy_file` preserving entry order, `1980-01-01` timestamps on written entries (`O2`).
   - Relationship-type discovery walked from `/_rels/.rels` (`O1`, `O12`, including OLE2 stream distinction).
   - Typed read-modify-write structs for `core.xml`, `app.xml`, `custom.xml`, `*.rels`, `[Content_Types].xml` + streaming `quick-xml` `NsReader` -> `Writer` for story parts (`T2`).
   - Broad detectors + narrow 4-layer graph cleanups (`O4`, `O5`, `O8`–`O11`) + `Corporate Clean` and `Fresh Document` presets (`O14`).
4. Commit sanitized Office-authored + LibreOffice fixtures under `src-tauri/tests/fixtures/` with a CI PII-leak grep check (`O13`).
5. Pass the M3 exit gate: no-op byte-identity property tests, malformed/duplicate-entry/zip-bomb tests, and real Microsoft 365 automation open-check (using `scripts/labs/office-lab.ps1` pattern) + Open XML SDK validation.
