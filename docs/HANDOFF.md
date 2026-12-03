# Session Handoff

- **Last updated:** 2026-12-03
- **Current Milestone:** M3 — Native OOXML Engine (`.docx`, `.xlsx`, `.pptx`) + Real Office Gate — **reopened, not complete.** A review of the first M3 pass (`0f80875`..`52b11cf`) found defects. The fixes are committed locally in `822d693` and pass every local check, but the M3 exit gate (Open XML SDK validation and the Microsoft 365 open-check) has not been re-run on the fixed engine.
- **Branch:** `main`. Local `main` is ahead of `origin/main` by two commits; `origin/main` is at `52b11cf` (the first-pass M3 commits were pushed before the review). Pushing the two new commits needs the project owner's approval.
  - (this commit) `docs(m3): reopen M3 after review and record the fix state`
  - `822d693` `fix(m3): close OOXML review findings in parsing, cleanup graph and verification`
  - `52b11cf` `docs(m3): record green CI and Open XML SDK validation results`
  - `8614f8f` `ci(m3): add Open XML SDK validation step for cleaned OOXML outputs`
  - `74210f1` `docs(m3): update PLAN.md checkboxes and session handoff`
  - `a7660d5` `test(m3): add sanitized Microsoft 365 fixtures, CI PII check, integration tests and Office gate`
  - `0f80875` `feat(m3): implement native OOXML engine, magic-byte router and M2 save integration`
  - Base M2 commit: `0c8149f` (`docs: M2 is complete with CI green`).
- **CI:** last green run is `47208148592` on `8614f8f` (pre-review engine, 2026-12-03). CI has not run on `822d693`.

## State
- Toolchain: Rust `1.100.1` (`rust-toolchain.toml`), Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64` (SHA-256 verified in `src-tauri/resources/exiftool/`). Only the .NET 8 runtime is installed locally, not the SDK, so the Open XML SDK validator (`scripts/ooxml-validator/`) runs only in CI.
- Dependencies: unchanged by the review fixes (`zip =9.9.0` deflate only, `quick-xml =0.42.0`, CI-only `DocumentFormat.OpenXml [3.5.1]`).
- Verified locally on `822d693` (Windows 11 / NTFS):
  - `npm run lint` — PASS
  - `npm run build` (`tsc --noEmit` + `vite build`) — PASS
  - `scripts/check-fixture-pii.ps1` — PASS (4 archives, 98 text/XML entries, 0 violations)
  - `cargo fmt --check` — PASS
  - `cargo clippy --all-targets --locked -- -D warnings` — PASS
  - `cargo test --locked` — **194 passed, 0 failed, 0 ignored**: 142 unit tests in `metaforge_lib` (39 of them OOXML), 28 M2 NTFS integration tests, 24 M3 OOXML integration tests
  - `cargo deny --locked check` — PASS
  - `cargo run --locked --example ooxml_office_gate -- <dir>` — wrote and passed the pre-replace verification on all 9 gate outputs
- Not run on `822d693`: Open XML SDK validation (CI only), the Microsoft 365 open-check (`scripts/labs/check-ooxml-office.ps1`, drives Word/Excel/PowerPoint), and CI.

## What the review fixes changed (`822d693`)
- **Crashes and parsing:** W3CDTF dates with non-ASCII characters are rejected instead of panicking. UTF-16 parts are re-declared as UTF-8 when rewritten; UTF-8 bytes that declare UTF-16 are rejected. Password-encrypted OOXML with a bare `DataSpaces` stream is no longer reported as rights-managed (only DRM data-space streams mean RMS).
- **ZIP container:** two end records that both reach the end of the file, or an end-record signature inside the archive comment, are rejected; the ZIP64 end record size must match the locator; `open_validated_archive` checks that the `zip` reader sees exactly the entries the validator accepted (name, offset, CRC, sizes) before any read, in the router, inspection, rewrite and verification. Entry lookup is indexed (case-insensitive).
- **Normalisation:** with `normalise_zip_timestamps_1980`, any entry that is not stored the way Office stores it (non-1980 time, an extra field other than ZIP64 such as NTFS times, or an entry comment) is re-stored with a 1980 time, no extra fields and no comment; its content is unchanged (CRC and size are checked). The `zip` crate's raw copy cannot drop extra fields or comments, so these entries are decompressed and recompressed. The archive comment is never copied.
- **Relationships:** targets and `[Content_Types].xml` part names are percent-decoded (per segment, never into `/` or `\`).
- **Properties:** `core.xml` / `app.xml` rewrites keep the original namespace prefixes and declarations and the fields' `xml:lang`; a canonical prefix bound to another namespace is refused with a plain message.
- **Story transforms:** Word and Excel transforms now copy the original bytes and splice only the changed spans (no event buffering or re-serialising), so untouched markup is byte-identical and very large shapes or parts are not held as events.
- **Word:** rsids (attributes and `w:rsid`/`w:rsids`/`w:rsidRoot` elements), `w14:docId`/`w15:docId`, comment anchors and revision identities are handled in every Word part reachable from the document (body, headers, footers, notes, comments, styles, settings, numbering, glossary), including text boxes and nested runs. Anonymising sets every revision author to `Author` and drops `w:date` and `w16du:dateUtc` on every Word element except `w:comment`, which covers moves and their range markers. `word/people.xml` is removed when revisions are anonymised. Tracked changes in any kept Word part (for example the glossary) block a clean unless the owner chooses to anonymise.
- **Package graph:** the walk follows every internal relationship of every reachable part, so external links and embedded files are found at any depth (for example a workbook behind a chart). When parts are removed, any part that is then no longer reachable (pictures in comments, images of removed note drawings, customXml property parts) is removed with them, together with the `.rels` of every removed part and their content-type overrides. Files that no relationship reaches are reported (`ooxml_unreferenced_parts`) and removed by Corporate Clean (`remove_unreferenced_parts`).
- **Findings:** new `ooxml_hyperlink_base` (Corporate Clean now clears `HyperlinkBase`), `ooxml_zip_comments`, and `ooxml_unreferenced_parts`; custom properties kept next to a sensitivity label are reported as kept (detected only) instead of being hidden by the label finding; rsid, tracked-change and cached-field findings name the actual parts; the macro finding names the VBA part and says plainly that files with macros are not changed.
- **Verification gate (`verify_ooxml_staged`):** besides the CRC/size, deleted-part, relationship and override checks, it now fails when a written part has an undeclared namespace prefix, when `core.xml`/`app.xml` do not hold exactly the values the rewrite meant to write, when a requested Word clean-up (rsids, document ids, comment anchors, revision identities) does not hold in any Word part, when `x15ac:absPath` survives, when a rewritten sheet keeps a `<legacyDrawing>` without a matching relationship, or (with normalisation) when any entry is not stored the Office way or an archive comment exists.
- **Messages:** plain wording for inspect-only package types, size limits, polyglot files, revision/TotalTime values and unreadable document dates.
- **Fixture privacy check:** `scripts/check-fixture-pii.ps1` and the Rust test `checked_in_fixtures_contain_no_personal_data_leaks` also reject any account `providerId` other than `SyntheticProvider`/`None`, 16-hex-digit user ids, `Windows Live`, personal OneDrive (`d.docs.live.net/`) and SharePoint (`-my.sharepoint.com/personal/`) addresses, `DESKTOP-`/`LAPTOP-` computer names, and the current user and computer names.
- **Tests added:** splicer, text-box anchors, tracked moves, styles/settings rsids, single-quoted attributes, UTF-16 output, huge VML shape, workbook wrapper removal, namespace check, end-record ambiguity, NTFS normalisation, percent-decoding, prefix preservation, date messages; integration tests for comment pictures, glossary tracked changes, styles rsids and percent-encoded targets; unused files, hyperlink base and labelled custom properties; Excel note drawing pictures and chart workbooks at depth; a tampered output failing verification; a streamed ZIP with data descriptors; no false "unused" or unknown-relationship findings on the four real fixtures.

## What Corporate Clean and Fresh Document do now
- **Corporate Clean:** clears `dc:creator`, `cp:lastModifiedBy`, `cp:lastPrinted`, `Company`, `Manager`, `Template`, `HyperlinkBase`; sets `cp:revision` to 1 and `TotalTime` to 0; removes comments and comment-author parts in Word, Excel and PowerPoint (with Word comment anchors, Excel note shapes, `<legacyDrawing>` and anything only they use), `docProps/custom.xml` (unless it holds a sensitivity label), thumbnails, rsids and document ids in every Word part, `x15ac:absPath`, SharePoint/document-management customXml, and unused files; normalises ZIP entries. It blocks on tracked changes unless the owner chooses to anonymise them.
- **Fresh Document:** sets `cp:revision` to 1, `TotalTime` to 0, clears `cp:lastPrinted`, sets created/modified to now (minute precision for Word), optionally clears authors and rsids/document ids, and normalises ZIP entries; comments and content are left alone.
- **Detected only:** tracked changes, sensitivity labels and properties kept with them, bibliography and other customXml, external relationships, printer settings, PivotTable caches, external workbook links, embedded files (their own metadata is not cleaned), embedded media (EXIF is not stripped), VBA macros, hidden sheets, speaker notes, cached Word fields, unknown relationship types.

## Evidence notes
- The Microsoft 365 open-check result recorded earlier (9/9 on Office build `16.0.20625`) was produced on the pre-review engine. It is the script's console output and was not stored in the repository. Excel opened the files with alerts off, so a silent repair would not have been reported.
- The no-op byte-identity checks run on every part of the four checked-in fixtures. They are fixed-input tests; there are no property-based tests yet.

## Not verified — do not claim these work
- The fixed engine (`822d693`) opened in real Word, Excel or PowerPoint, and its outputs under the Open XML SDK validator.
- Real LibreOffice-authored OOXML files (`soffice` not installed locally; non-standard prefixes, date-only/minute W3CDTF and non-1980 ZIP stamps are tested with programmatic packages).
- Real Excel 365 threaded comments (`xl/threadedComments/*` + `xl/persons/*`); the relationship types are handled, but the checked-in Excel fixture only has a legacy note.
- Office versions other than desktop Microsoft 365 build `16.0.20625`.
- Real Office-authored Strict OOXML, macro-enabled, digitally signed, password-encrypted or RMS-protected files (tested with synthetic ZIP/OLE2 containers only).
- M2 items still unverified: FAT32 / exFAT / network shares, real Controlled Folder Access denial, real OneDrive online-only file, real sync client attributes, and compiling `platform/unix.rs`.

## Open decisions for the project owner
1. **Push the review fixes.** `822d693` and this handoff commit are local only. Pushing starts CI, which includes the Open XML SDK validation of the new outputs.
2. **Unused files in Fresh Document.** Only Corporate Clean removes files the document does not use. Should Fresh Document remove them too?
3. **Other named data streams on in-place overwrite.** `ReplaceFileW` keeps every named stream of the original. MetaForge lists them (`carried_streams`) and warns that it did not examine them, but does not remove them. Should Overwrite offer to remove streams other than the download marker?
4. **A save is refused when the crash journal cannot be written** (so no untracked temp file is ever created). Confirm this is the wanted trade-off.

## Exact Next Step
1. With the project owner's approval, push `main` and confirm CI is green on the new head, including the Open XML SDK validation step (expect `files=9 failed=0`).
2. Close Word, Excel and PowerPoint, then re-run `scripts/labs/check-ooxml-office.ps1` on the fixed engine. Save its output to `scripts/labs/expected-output/` and confirm that Excel did not repair either workbook (for example open with alerts on, or check the workbook name for a repair marker).
3. If both pass, tick the remaining M3 exit-gate items in `docs/PLAN.md`, mark M3 complete, and move to **M4 — PDF Corpus Spike & PDF Engine** (`docs/PLAN.md` §5.2 and §8; read `ADR-005` and `ADR-012` first).
