# Session Handoff

- **Last updated:** 2026-12-03
- **Current Milestone:** M2 — complete locally, after a review that found and fixed defects in the first M2 commit. Next: **M3 — Native OOXML Engine (`.docx`, `.xlsx`, `.pptx`) + Real Office Gate**.
- **Branch:** `main`. Code state: commit `2d891b2` (`fix(m2): harden the save layer, timestamp engine and NTFS tests after review`), on top of `76bb772` (first M2 commit).
- **Not pushed:** `main` is ahead of `origin/main` by the M2 commits. **CI has not run on any M2 code yet.** Pushing is the project owner's call.

## State
- Toolchain: Rust `1.100.1` (`rust-toolchain.toml`), Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64` (SHA-256 verified in `src-tauri/resources/exiftool/`).
- Dependencies unchanged (`Cargo.lock` untouched). Extra features enabled on the already-locked `windows-sys 0.61`: `Win32_System_Time`, `Win32_System_Com`, `Win32_System_Registry`, `Win32_UI_Shell`.
- Local checks, all passing on Windows 11 / NTFS:
  - `npm run lint`, `npm run build`
  - `cargo fmt --check`
  - `cargo clippy --all-targets --locked -- -D warnings`
  - `cargo test --locked` — **114 tests**: 88 unit tests + 26 NTFS integration tests (`src-tauri/tests/m2_ntfs_safety.rs`). The integration suite was run repeatedly; the two race tests are timing-dependent in *which* outcome they hit, not in whether they pass.
  - `cargo deny --locked check` (`advisories ok, bans ok, licenses ok, sources ok`)

## What the review changed (where to look)
- **Crash clean-up (`safety/staging.rs`).** The first version deleted every file in a document's folder whose name looked like a temp file. Now each staged file is written into a crash journal (`<app local data>/staging-journal`, one locked entry per live save) *before* it is created, and the start-up sweep deletes exactly the journalled files. A journal entry can only ever delete a regular file with the exact staging name `<hint>.metaforge.tmp.<16 hex>` (plus ExifTool's `_exiftool_tmp` beside it). If the journal cannot be written, the save is refused.
- **Verification is enforced by the type (`safety/staging.rs`).** `StagedFile::verify_with` returns a `VerifiedStagedFile`; `commit_staged_file` accepts nothing else.
- **Save-as-Copy and Save As (`safety/replace.rs`).** Copy names are claimed atomically (no overwrite of a file created in the meantime; next name is tried). Save As replaces the picked destination but refuses the original under any spelling or hard link. A different drive is handled by re-staging on that drive. The download marker is carried byte for byte, and a tunnelled creation date is corrected.
- **Order of operations (`safety/replace.rs`).** Everything that can be refused (unstorable date, bad suffix, missing confirmation, original changed, Read-only without consent) is refused before anything changes. After the output is in place nothing fails the save: later problems are `warnings` on the outcome.
- **In-place overwrite (`safety/replace.rs`).** What a fallback needs is captured from the verified original before the replacement. A scanner holding the temp file is retried briefly. If `ReplaceFileW` stops part-way, the original is found by file identity and put back; if the name is taken the error names the file (`original_renamed_aside`, `output_kept_aside`). The fallback warning lists what was and was not carried over. No backup file is ever requested (ADR-004).
- **Windows layer (`platform/windows.rs`).** Long-path prefix for raw Win32 calls; online-only check by name before any handle is opened; in-use detection by handle; Controlled Folder Access read from the registry and reported only on evidence; alternate data streams listed with bounds-checked parsing; local times skipped or repeated by a clock change are detected.
- **Registry (`registry.rs`).** `refresh_after_save(id, placed)` accepts only the file exactly as the save left it (`ReplaceOutcome::placed`). `open_verified` reports `access_time_protected`.
- **Timestamp engine (`engines/timestamps/`).** A date without a time zone is compared as the range it can denote (−14 h … +12 h). Placeholder dates (1601, 1904, 1970, 1980) are reported once and excluded from earlier/later rules. Cloud detection prefers the sync programs' own records and words a mere folder name as "may be". `TypedTime` parsing is length- and ASCII-checked; `kind` must match the value. `apply_os_timestamps` returns what the drive actually stored.
- **Frontend (`src/lib/visible-text.ts`).** `hasHiddenCharacters` no longer answers "none" for a value it did not finish scanning.

Rule ids (11): `os_created_after_modified`, `internal_created_after_modified`, `future_timestamp`, `sentinel_timestamp`, `archive_non_1980_timestamps`, `internal_modified_later_than_os`, `internal_created_later_than_os`, `os_created_newer_than_internal`, `cloud_synced_folder`, `cloud_placeholder`, `internal_time_zone_unknown`.

New error codes for the frontend: `staged_file_busy`, `save_failed`, `original_renamed_aside`, `output_kept_aside`.

## Observed Windows behaviour (measured on this machine, Windows 11, NTFS)
- `ReplaceFileW` without a backup name renames the original to `<name>~RF<hex>.TMP` for an instant. If another program creates a file under the document's name in that instant:
  - it closes its file at once → error 1176: Windows rolls back by itself and puts the original back **over the other program's new file**; the staged file is intact. The save reports `save_failed`; the original is untouched.
  - it keeps its file open → error 1177: the original stays under the `~RF` name; the save reports `original_renamed_aside` with that name.
- NTFS tunnelling is active: a re-used name inherits the creation date of the file that had it seconds before. Copies correct this.
- Plain reads do update last-access time on this volume; reads through `open_verified` do not.

## Not verified — do not claim these work
- **FAT32 / exFAT / network shares.** No such volume was available. The fallback path is tested on NTFS by injecting a `ReplaceFileW` failure; that Windows reports "unsupported" there as error 1 or 50 is an assumption.
- **A real Controlled Folder Access denial** (the feature was not switched on) and **a real OneDrive online-only file** (tested with `FILE_ATTRIBUTE_OFFLINE` set by hand).
- **`platform/unix.rs`** mirrors the Windows signatures by hand and was not compiled: only the Windows target is installed.
- **CI** on the M2 commits (not pushed).

## Open decisions for the project owner
1. **Push `main`** so CI runs on the M2 commits.
2. **Other named data streams on in-place overwrite.** `ReplaceFileW` keeps every named stream of the original. MetaForge now lists them (`carried_streams`) and warns that it did not examine them, but does not remove them. Should Overwrite offer to remove streams other than the download marker?
3. **A save is refused when the crash journal cannot be written** (so no untracked temp file is ever created). Confirm this is the wanted trade-off.

## Notes for M3
- Use the save pipeline as is: `Arc<StagingJournal>` is in Tauri state → `StagedFile::create_in(&journal, folder, hint, estimated_bytes)` → write through `writer()` (call `close_writer()` before an external tool opens the file) → `verify_with(|path| …)` → `commit_staged_file(staged, original, snapshot, mode, final_os_times)` → show `warnings` → for an in-place save, `registry.refresh_after_save(id, placed)` when `placed` is `Some`.
- Call `read_os_timestamps(path)` **before** reading a file's content, then pass it to `build_timestamp_report(os, internal, archive)`.
- `TypedTime::parse_iso` needs at least seconds. OOXML allows date-only and minute-precision W3CDTF values (`2026-12-01`, `2026-12-01T20:14Z`); the OOXML engine must handle those without inventing precision.
- No save command is exposed to the frontend yet; M2 is library code and tests.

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
