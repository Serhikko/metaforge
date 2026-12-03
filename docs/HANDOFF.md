# Session Handoff

- **Last updated:** 2026-12-03
- **Current Milestone:** M2 — complete, CI green, after two review passes that found and fixed defects. Next: **M3 — Native OOXML Engine (`.docx`, `.xlsx`, `.pptx`) + Real Office Gate**.
- **Branch:** `main`. Code state: commit `0d839a3` (`fix(m2): word cloud, online-only and time-zone findings as what was observed`), on top of `2fb1eb8` (second review pass), `2d891b2` (first review pass) and `76bb772` (first M2 commit).
- **Pushed:** `main` is on GitHub. CI passed on `1295078` (the code of `0d839a3` plus its handoff), run `47097503655` on `windows-latest`, 2026-12-03: fmt, clippy, 102 unit + 28 NTFS integration tests, `cargo deny`.

## State
- Toolchain: Rust `1.100.1` (`rust-toolchain.toml`), Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64` (SHA-256 verified in `src-tauri/resources/exiftool/`).
- Dependencies unchanged (`Cargo.lock` untouched). Extra features enabled on the already-locked `windows-sys 0.61`: `Win32_System_Time`, `Win32_System_Com`, `Win32_System_Registry`, `Win32_UI_Shell`.
- Local checks, all passing on Windows 11 / NTFS:
  - `npm run lint`, `npm run build`
  - `cargo fmt --check`
  - `cargo clippy --all-targets --locked -- -D warnings`
  - `cargo test --locked` — **130 tests**: 102 unit tests + 28 NTFS integration tests (`src-tauri/tests/m2_ntfs_safety.rs`). The whole suite was run four times in a row; the two race tests are timing-dependent in *which* outcome they hit, not in whether they pass.
  - `cargo deny --locked check` (`advisories ok, bans ok, licenses ok, sources ok`)

## What the first review pass changed (commit `2d891b2`)
- **Crash clean-up (`safety/staging.rs`).** Each staged file is written into a crash journal (`<app local data>/staging-journal`, one locked entry per live save) *before* it is created, and the start-up sweep deletes exactly the journalled files, never by name pattern. A journal entry can only ever delete a regular file with the exact staging name `<hint>.metaforge.tmp.<16 hex>` (plus ExifTool's `_exiftool_tmp` beside it). If the journal cannot be written, the save is refused.
- **Verification is enforced by the type.** `StagedFile::verify_with` returns a `VerifiedStagedFile`; `commit_staged_file` accepts nothing else.
- **Save-as-Copy and Save As.** Copy names are claimed atomically. Save As replaces the picked destination but refuses the original under any spelling or hard link. A different drive is handled by re-staging on that drive. The download marker is carried byte for byte, and a tunnelled creation date is corrected.
- **Order of operations.** Everything that can be refused is refused before anything changes. After the output is in place nothing fails the save: later problems are `warnings` on the outcome.
- **In-place overwrite.** What a fallback needs is captured from the verified original first. A scanner holding the temp file is retried briefly. If `ReplaceFileW` stops part-way the original is found and put back; if the name is taken the error names the file. No backup file is ever requested (ADR-004).
- **Windows layer, registry, timestamp engine, frontend.** Long paths, online-only check before any handle is opened, in-use detection by handle, evidence-based Controlled Folder Access message, bounds-checked stream listing, `refresh_after_save`, zone-less dates compared as ranges, placeholder dates kept out of comparisons, hardened `TypedTime` parsing, `hasHiddenCharacters` no longer answers "none" for a value it did not finish scanning.

## What the second review pass changed (commits `2fb1eb8` and `0d839a3`)
An independent review of `2d891b2` confirmed ten further defects. All are fixed in `2fb1eb8` and each has a test. A check of `2fb1eb8` itself (including real `ReplaceFileW` races with Read-only and hard-linked originals) found no way to lose or corrupt a file; it did find statements worded more firmly than their evidence, which `0d839a3` corrects.
- **Read-only original on a drive without `ReplaceFileW` always failed (regression of `2d891b2`).** The guard that restores the Read-only attribute kept a handle open, and `MoveFileExW` cannot replace a file that has any open handle. The handle is now released before the fallback and the attribute is put back through the path, only if the path still leads to the same file. If the original has other hard links, the fallback cannot reach them and says so in a warning.
- **A failed overwrite of a Read-only file could not be retried.** Clearing and restoring the attribute moves the file system's change time, so the registry refused the retry with `file_changed`. `commit_staged_file` now returns `Result<ReplaceOutcome, SaveError>`; `SaveError { error, original_after }` carries the original's snapshot as the failed attempt left it (same file, size and modified time), for `registry.refresh_after_save(id, original_after)`. A document that another program holds open is now refused *before* anything about it is touched.
- **"Access denied" for a destination that is merely open.** Windows reports a `MoveFileExW` replace onto a file with any open handle as error 5. `platform::is_open_elsewhere` detects that, so Save As onto an open file reports `file_in_use` instead of a permission or Controlled Folder Access message.
- **Recovery could take another hard link for the moved-aside original.** When the original has other hard links, or the drive has no stable file ids (FAT, exFAT, some network drives), only Windows' own `<name>~RF….TMP` names are considered; without stable ids the original is recognised by size and modified time.
- **A kept last copy could be swept later.** A journal entry is now emptied while still locked before it is deleted, so a file kept on purpose is safe even if the entry itself cannot be removed.
- **Wording.** A missing file is no longer reported as a missing folder; an original that vanished during the save is `file_missing`.
- **Two zone-less dates were compared as written and reported as an anomaly.** That is now an anomaly only when it holds in every pair of time zones (more than 26 hours apart). A pair that merely reads the wrong way round is the new **notable** finding `internal_created_reads_after_modified`, which says that the file alone cannot tell which moment came first.
- **Cloud wording.** No kind of evidence proves that a file is being synced now, so none is worded as if it did. Each finding states what was observed and what follows *if* the file is synced: a configured sync folder ("In the folder X is set up to sync"), a cloud-sync mark on the file ("Carries a cloud-sync mark"; a provider is named only as what the location suggests), a drive label, a folder name. The sync program's own settings are consulted first. The online-only finding and error likewise say "marked as online-only" and "may" download.
- **Time-zone messages.** Windows keeps one set of rules per calendar year, so near 1 January of a year in which a zone's rules changed it can call a local time repeated or skipped although it happened once. The note and the error now say what Windows' time-zone data reports ("usually because the clocks were set back/forward") instead of asserting a clock change, and a skipped local time has its own error `local_time_skipped` instead of the generic `invalid_timestamp`.

Rule ids (12): `os_created_after_modified`, `internal_created_after_modified`, `internal_created_reads_after_modified`, `future_timestamp`, `sentinel_timestamp`, `archive_non_1980_timestamps`, `internal_modified_later_than_os`, `internal_created_later_than_os`, `os_created_newer_than_internal`, `cloud_synced_folder`, `cloud_placeholder`, `internal_time_zone_unknown`.

Error codes: the full list is `AppError::code` in `src-tauri/src/error.rs` (24 codes; 13 were added in M2 and the frontend handles none of them specially yet). Added by the two review passes: `staged_file_busy`, `save_failed`, `original_renamed_aside`, `output_kept_aside`, `local_time_skipped`. Three codes call for a confirmation prompt rather than an error message: `read_only_file`, `overwrite_not_confirmed`, `cloud_placeholder`.

## Observed Windows behaviour (measured on this machine, Windows 11, NTFS)
- `ReplaceFileW` without a backup name renames the original to `<name>~RF<hex>.TMP` for an instant. If another program creates a file under the document's name in that instant:
  - it closes its file at once → error 1176: Windows rolls back by itself and puts the original back **over the other program's new file**; the staged file is intact. The save reports `save_failed`; the original is untouched.
  - it keeps its file open → error 1177: the original stays under the `~RF` name; the save reports `original_renamed_aside` with that name.
- `ReplaceFileW` succeeds while other handles to the original share delete access and fails with error 32 otherwise. `MoveFileExW` with replace fails with error 5 while the destination has *any* open handle, even one opened for attributes only.
- Clearing and restoring an attribute, and a rename away and back, both move the NTFS change time. Size and modified time stay the same.
- The pinned and unpinned attribute bits (which sync programs use) can be set on any file with `SetFileAttributesW` and stay on it through a rename and through `CopyFile`. `FILE_ATTRIBUTE_OFFLINE` can be set by hand as well.
- NTFS tunnelling is active: a re-used name inherits the creation date of the file that had it seconds before. Copies correct this.
- Plain reads do update last-access time on this volume; reads through `open_verified` do not.

## Not verified — do not claim these work
- **FAT32 / exFAT / network shares.** No such volume was available. The fallback and the no-file-id recovery are tested on NTFS by injecting a `ReplaceFileW` failure or a zeroed file id; that Windows reports "unsupported" there as error 1 or 50 is an assumption.
- **A real Controlled Folder Access denial** (the feature was not switched on) and **a real OneDrive online-only file** (tested with `FILE_ATTRIBUTE_OFFLINE` set by hand).
- **What a real sync client puts on the files it manages.** No sync client was used. Which attributes a synced, locally available file carries, and whether Explorer keeps them when such a file is copied out of a synced folder, is not known; the wording therefore claims nothing from them.
- **`platform/unix.rs`** mirrors the Windows signatures by hand and was not compiled: only the Windows target is installed.
- The NTFS integration tests ran on CI's `windows-latest` runner as well as on this machine; both are NTFS. That is still no evidence for other file systems.

## Known limits (deliberate, documented in code)
- A failed in-place attempt on a Read-only file leaves the file system's change time moved. It is not reset: MetaForge never tampers with file-system evidence it has no reason to change.
- On a drive without `ReplaceFileW`, a Read-only original's *other* hard links lose the Read-only attribute; the save says so in a warning.
- Repeated or skipped local times are whatever Windows' time-zone data says (see above).
- Whether a file is really inside a sync root registered with Windows is not asked (the Cloud Files API could answer it). Until that is added and tested against a real sync client, every cloud finding stays conditional.
- ExifTool's own `_exiftool_tmp` file beside a staged file is removed by the start-up sweep, not when a staged file is dropped. Nothing writes through ExifTool yet; handle it in the milestone that adds ExifTool writes.

## Open decisions for the project owner
1. **Other named data streams on in-place overwrite.** `ReplaceFileW` keeps every named stream of the original. MetaForge lists them (`carried_streams`) and warns that it did not examine them, but does not remove them. Should Overwrite offer to remove streams other than the download marker?
2. **A save is refused when the crash journal cannot be written** (so no untracked temp file is ever created). Confirm this is the wanted trade-off.

## Notes for M3
- Use the save pipeline as is: `Arc<StagingJournal>` is in Tauri state → `StagedFile::create_in(&journal, folder, hint, estimated_bytes)` → write through `writer()` (call `close_writer()` before an external tool opens the file) → `verify_with(|path| …)` → `commit_staged_file(staged, original, snapshot, mode, final_os_times)`.
  - On `Ok(outcome)`: show `outcome.warnings`; for an in-place save call `registry.refresh_after_save(id, placed)` when `outcome.placed` is `Some`.
  - On `Err(failure)`: show `failure.error`; when `failure.original_after` is `Some`, call `registry.refresh_after_save(id, snapshot)` with it so the user can try again without adding the file anew.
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
