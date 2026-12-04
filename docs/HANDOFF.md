# Session Handoff

- **Last updated:** 2026-12-04
- **Current Milestone:** M3 — Native OOXML Engine (`.docx`, `.xlsx`, `.pptx`) + Real Office Gate — **complete (2026-12-04).** A review of the first M3 pass (`0f80875`..`52b11cf`) found defects, fixed in `822d693`. A second, independent review of that fix found six more, fixed in `f90ee2d`. A third review of `f90ee2d` found six more, fixed in `3ba607b`. The whole exit gate was re-run on the fixed engine: local checks, CI with the Open XML SDK validation, and the Microsoft 365 open-check. The LibreOffice fixtures item stays open, as it was when M3 was first marked complete. Next: **M4 — PDF Corpus Spike & PDF Engine**.
- **Branch:** `main`. `origin/main` is at `d3e2591` (pushed 2026-12-04 with the project owner's approval). The three commits above it are local until they are pushed. Pushing needs the project owner's approval.
  - (this commit) `docs(m3): M3 is complete after the Office open-check on the fixed engine`
  - `c80556f` `test(m3): check that Office refuses broken copies in the open-check and record a run on the fixed engine`
  - `da87af5` `docs(m3): record green CI and Open XML SDK validation on the fixed engine`
  - `d3e2591` `docs(m3): record the third review fixes and local check results`
  - `3ba607b` `fix(m3): resolve part names like discovery, find ECMA core properties and keep slide extensions`
  - `a768197` `docs(m3): record the second review fixes and local check results`
  - `f90ee2d` `fix(m3): handle encoded part names, hidden end records, normalisation budget, repeated BOMs and slide comment links`
  - `568708f` `docs(m3): reopen M3 after review and record the fix state`
  - `822d693` `fix(m3): close OOXML review findings in parsing, cleanup graph and verification`
  - `52b11cf` `docs(m3): record green CI and Open XML SDK validation results`
  - `8614f8f` `ci(m3): add Open XML SDK validation step for cleaned OOXML outputs`
  - `74210f1` `docs(m3): update PLAN.md checkboxes and session handoff`
  - `a7660d5` `test(m3): add sanitized Microsoft 365 fixtures, CI PII check, integration tests and Office gate`
  - `0f80875` `feat(m3): implement native OOXML engine, magic-byte router and M2 save integration`
  - Base M2 commit: `0c8149f` (`docs: M2 is complete with CI green`).
- **CI:** green run `47238580261` on `d3e2591` (engine `3ba607b`, 2026-12-04): fixture PII check (4 archives, 98 entries, 0 violations), 149 unit + 28 M2 + 30 M3 tests, and Open XML SDK validation `files=9 failed=0 total_errors=0` (the three fixture baselines also report 0 errors). The previous green run was `47208148592` on the pre-review engine (`8614f8f`).

## State
- Toolchain: Rust `1.100.1` (`rust-toolchain.toml`), Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64` (SHA-256 verified in `src-tauri/resources/exiftool/`). Only the .NET 8 runtime is installed locally, not the SDK, so the Open XML SDK validator (`scripts/ooxml-validator/`) runs only in CI.
- Dependencies: unchanged by all three review fixes (`zip =9.9.0` deflate only, `quick-xml =0.42.0`, CI-only `DocumentFormat.OpenXml [3.5.1]`).
- Verified locally on `3ba607b` (Windows 11 / NTFS):
  - `npm run lint` — PASS
  - `npm run build` (`tsc --noEmit` + `vite build`) — PASS
  - `scripts/check-fixture-pii.ps1` — PASS (4 archives, 98 text/XML entries, 0 violations)
  - `cargo fmt --check` — PASS
  - `cargo clippy --all-targets --locked -- -D warnings` — PASS
  - `cargo test --locked` — **207 passed, 0 failed, 0 ignored**: 149 unit tests in `metaforge_lib` (46 of them OOXML, 1 router), 28 M2 NTFS integration tests, 30 M3 OOXML integration tests
  - `cargo deny --locked check` — PASS
  - `cargo run --locked --example ooxml_office_gate -- <dir>` — wrote and passed the pre-replace verification on all 9 gate outputs
  - The four new integration tests for the third review (ECMA-376 core-properties type, dangling core-properties relationship, relationship files named in another case, both spellings of a part name) were also run against the `f90ee2d` engine and fail there, so they test the fixed behaviour. The same was done for the second review's three new tests against `822d693`.
- Microsoft 365 open-check on the fixed engine (2026-12-04, built from `da87af5`, engine `3ba607b`, Office build `16.0.20625`, Windows 11 build 26300):
  - `pwsh -File scripts/labs/check-ooxml-office.ps1` — PASS, exit code 0: `REAL_OFFICE_GATE_PASSED=9/9 BROKEN_COPIES_REFUSED=4/4`. All 9 outputs open with the expected comments, revisions (two, by `Author`, in the anonymised file), body text, cell values, slide title and speaker note. The standard output is recorded in `scripts/labs/expected-output/ooxml-office-gate.txt`.
  - New in `c80556f`: the open-check also opens four broken copies of its outputs (Word and PowerPoint with comment parts missing; Excel with rows out of order, or with text in a number cell) and fails unless each application refuses them.
- Repair behaviour, checked by hand the same day with throwaway scripts that are not in the repository:
  - Opened by hand (the application started with the file name), each of those four kinds of broken file brings up the application's repair offer: Word "found unreadable content … recover the contents?", Excel "We found a problem with some content … try to recover?", PowerPoint "found a problem with content … can attempt to repair". With the open-check's automation settings, all four are refused instead.
  - Two other broken workbooks (an unknown element in a sheet; a comments part missing behind its links) open through automation and also open by hand without any dialog. Word and PowerPoint also opened copies with an unknown element in the body or slide without any prompt, even with alerts on.
  - The two cleaned workbooks open by hand without a dialog. All 9 outputs also open through automation with alerts on, each in its own process with a 40-second limit, without any prompt; two of the Word outputs (`word_corporate_clean.docx`, `word_tracked_anonymised.docx`) and both PowerPoint outputs were also opened that way with a visible window.
  - One unexplained result: in one alerts-on automation run, the workbook with an unknown element did not return within 40 seconds. Three repeats and an open by hand showed no dialog, and the cause was not found.

## What the third review fixes changed (`3ba607b`)
- **Part names in both spellings:** when the archive holds both `word/styles one.xml` and `word/styles%20one.xml`, pruning overrides and verifying relationships now resolve a name the way discovery does (decoded name first, then the name as written). Before, the override of the used part could be pruned together with the unused leftover, and verification could fail a correct output because the other spelling of a relationship target named the removed leftover.
- **ECMA-376 1st edition core properties:** the core-properties relationship type of the 1st edition (`.../officeDocument/2006/relationships/metadata/core-properties`, any letter case) is now recognised. Such a `core.xml` is inspected, reported and edited in place; before, it was not inspected at all.
- **Creating `core.xml` / `app.xml`:** a created part never overwrites an entry that another relationship uses (it gets a free name such as `docProps/core1.xml`), and a relationship of the same kind whose target is missing is replaced instead of kept next to the new one. Fresh Document is now covered by the same tests as Corporate Clean.
- **Relationship files named in another case:** OPC part names are case-insensitive. The removed relationship ids are now recorded under the real part name, so a clean whose `.rels` is stored as, for example, `word/_rels/Document.xml.rels` removes the comment anchors, note drawings and slide comment links, and verification checks them.
- **ZIP end record:** the hidden-signature check now looks only where another end record could start. Before, a valid archive could be refused when bytes of the end record itself (for example the central-directory offset) happened to read as a signature where no record could start.
- **PowerPoint extension lists:** a slide's `<p:extLst>` entries wrapped in `mc:AlternateContent` are handled; only the extension holding the removed comment link is dropped and the rest are kept.

## What the second review fixes changed (`f90ee2d`)
- **Percent-encoded ZIP item names:** some packaging libraries store a part named `/word/media/my%20logo.png` under the ZIP item name `word/media/my%20logo.png` rather than `word/media/my logo.png`. Relationship targets are now matched against the decoded name first and then the name as written, and `[Content_Types].xml` part names in both forms. Before, such a part was reported as unused and Corporate Clean deleted it while the relationship to it stayed, and the verifier did not notice. Relationships and overrides of removed parts are now pruned, and checked by verification, in both forms. The router uses the same lookup.
- **ZIP end record:** an end-record signature anywhere after the start of the real end record is rejected, including one that starts in the record's own comment-length field and runs into the comment (backwards-scanning parsers would stop there).
- **Normalisation:** an entry whose only differences from the Office form are a non-1980 time and an extended-timestamp extra field (`0x5455`) is raw-copied with a 1980 time, without decompressing. Entries that must still be decompressed (other extra fields such as NTFS times, or an entry comment) have their declared size charged to the pass's 1 GiB inflation budget first, so a package of many highly compressed entries is refused (`ArchiveLimitExceeded`) instead of being inflated without limit.
- **Byte-order marks:** an XML part that still starts with a byte-order mark after the first one is removed (UTF-8 or UTF-16) is refused as malformed; parsers disagree on such parts.
- **PowerPoint modern comments:** a slide points at its modern comments with `<p188:commentRel r:id>` inside a `<p:ext>`. Removing the comments now removes that `<p:ext>` too (and the `<p:extLst>` when nothing else is left in it); other extensions such as `p14:creationId` stay. Before, the slide kept a link to a relationship that no longer existed, and PowerPoint may report such a file as damaged.
- **Removed relationship ids:** the rewrite records which relationship ids it removed from each part, and verification fails if a kept XML part still refers to one of them through any relationship attribute (`r:id`, `r:embed`, `r:link`...).
- **Orphan `core.xml` / `app.xml`:** when these parts must be created (no package relationship reaches them) but an entry with that name is already in the archive, that entry is replaced in place, its old content-type override is dropped and a single new override and relationship are written. Before, the rewrite tried to add a second entry with the same name while Corporate Clean also removed the old one as unused, and the save failed verification.

## What the first review fixes changed (`822d693`)
- **Crashes and parsing:** W3CDTF dates with non-ASCII characters are rejected instead of panicking. UTF-16 parts are re-declared as UTF-8 when rewritten; UTF-8 bytes that declare UTF-16 are rejected. Password-encrypted OOXML with a bare `DataSpaces` stream is no longer reported as rights-managed (only DRM data-space streams mean RMS).
- **ZIP container:** two end records that both reach the end of the file, or an end-record signature inside the archive comment, are rejected; the ZIP64 end record size must match the locator; `open_validated_archive` checks that the `zip` reader sees exactly the entries the validator accepted (name, offset, CRC, sizes) before any read, in the router, inspection, rewrite and verification. Entry lookup is indexed (case-insensitive).
- **Normalisation:** with `normalise_zip_timestamps_1980`, any entry that is not stored the way Office stores it (non-1980 time, an extra field other than ZIP64 such as NTFS times, or an entry comment) is re-stored with a 1980 time, no extra fields and no comment; its content is unchanged (CRC and size are checked). The archive comment is never copied.
- **Relationships:** targets and `[Content_Types].xml` part names are percent-decoded (per segment, never into `/` or `\`).
- **Properties:** `core.xml` / `app.xml` rewrites keep the original namespace prefixes and declarations and the fields' `xml:lang`; a canonical prefix bound to another namespace is refused with a plain message.
- **Story transforms:** Word and Excel transforms copy the original bytes and splice only the changed spans (no event buffering or re-serialising), so untouched markup is byte-identical and very large shapes or parts are not held as events.
- **Word:** rsids (attributes and `w:rsid`/`w:rsids`/`w:rsidRoot` elements), `w14:docId`/`w15:docId`, comment anchors and revision identities are handled in every Word part reachable from the document (body, headers, footers, notes, comments, styles, settings, numbering, glossary), including text boxes and nested runs. Anonymising sets every revision author to `Author` and drops `w:date` and `w16du:dateUtc` on every Word element except `w:comment`, which covers moves and their range markers. `word/people.xml` is removed when revisions are anonymised. Tracked changes in any kept Word part (for example the glossary) block a clean unless the owner chooses to anonymise.
- **Package graph:** the walk follows every internal relationship of every reachable part, so external links and embedded files are found at any depth (for example a workbook behind a chart). When parts are removed, any part that is then no longer reachable (pictures in comments, images of removed note drawings, customXml property parts) is removed with them, together with the `.rels` of every removed part and their content-type overrides. Files that no relationship reaches are reported (`ooxml_unreferenced_parts`) and removed by Corporate Clean (`remove_unreferenced_parts`).
- **Findings:** new `ooxml_hyperlink_base` (Corporate Clean now clears `HyperlinkBase`), `ooxml_zip_comments`, and `ooxml_unreferenced_parts`; custom properties kept next to a sensitivity label are reported as kept (detected only); rsid, tracked-change and cached-field findings name the actual parts; the macro finding names the VBA part and says plainly that files with macros are not changed.
- **Verification gate (`verify_ooxml_staged`):** besides the CRC/size, deleted-part, relationship and override checks, it fails when a written part has an undeclared namespace prefix, when `core.xml`/`app.xml` do not hold exactly the values the rewrite meant to write, when a requested Word clean-up does not hold in any Word part, when `x15ac:absPath` survives, when a rewritten sheet keeps a `<legacyDrawing>` without a matching relationship, or (with normalisation) when any entry is not stored the Office way or an archive comment exists.
- **Fixture privacy check:** `scripts/check-fixture-pii.ps1` and the Rust test `checked_in_fixtures_contain_no_personal_data_leaks` also reject any account `providerId` other than `SyntheticProvider`/`None`, 16-hex-digit user ids, `Windows Live`, personal OneDrive (`d.docs.live.net/`) and SharePoint (`-my.sharepoint.com/personal/`) addresses, `DESKTOP-`/`LAPTOP-` computer names, and the current user and computer names.

## What Corporate Clean and Fresh Document do now
- **Corporate Clean:** clears `dc:creator`, `cp:lastModifiedBy`, `cp:lastPrinted`, `Company`, `Manager`, `Template`, `HyperlinkBase`; sets `cp:revision` to 1 and `TotalTime` to 0; removes comments and comment-author parts in Word, Excel and PowerPoint (with Word comment anchors, Excel note shapes and `<legacyDrawing>`, PowerPoint slide comment links, and anything only they use), `docProps/custom.xml` (unless it holds a sensitivity label), thumbnails, rsids and document ids in every Word part, `x15ac:absPath`, SharePoint/document-management customXml, and unused files; normalises ZIP entries. It blocks on tracked changes unless the owner chooses to anonymise them.
- **Fresh Document:** sets `cp:revision` to 1, `TotalTime` to 0, clears `cp:lastPrinted`, sets created/modified to now (minute precision for Word), optionally clears authors and rsids/document ids, and normalises ZIP entries; comments and content are left alone.
- **Detected only:** tracked changes, sensitivity labels and properties kept with them, bibliography and other customXml, external relationships, printer settings, PivotTable caches, external workbook links, embedded files (their own metadata is not cleaned), embedded media (EXIF is not stripped), VBA macros, hidden sheets, speaker notes, cached Word fields, unknown relationship types.

## Evidence notes
- The Microsoft 365 open-check result on the pre-review engine (9/9, 2026-12-03) was not stored. The run on the fixed engine is stored in `scripts/labs/expected-output/ooxml-office-gate.txt`.
- The open-check opens files through automation with alerts off. That an application refuses, rather than quietly repairs, a file that needs a repair has been shown only for the four kinds of damage above, on one Office build.
- The no-op byte-identity checks run on every part of the four checked-in fixtures. They are fixed-input tests; there are no property-based tests yet.
- The percent-encoded ZIP item name case is tested with a synthetic package; no file from a library that stores encoded names is checked in.
- The ECMA-376 1st edition core-properties type, both spellings of a part name and the dangling relationship are tested with synthetic packages; relationship files named in another case are tested by renaming entries of the checked-in fixtures. No real file with these traits is checked in.

## Not verified — do not claim these work
- The Word and PowerPoint gate outputs opened by hand (they were opened only through automation). Real documents beyond the four checked-in fixtures cleaned by the fixed engine and opened in Office.
- Whether Office quietly repairs, through automation, kinds of damage other than the ones tried.
- Real LibreOffice-authored OOXML files (`soffice` not installed locally; non-standard prefixes, date-only/minute W3CDTF and non-1980 ZIP stamps are tested with programmatic packages).
- Real Excel 365 threaded comments (`xl/threadedComments/*` + `xl/persons/*`); the relationship types are handled, but the checked-in Excel fixture only has a legacy note.
- Office versions other than desktop Microsoft 365 build `16.0.20625`.
- Real Office-authored Strict OOXML, macro-enabled, digitally signed, password-encrypted or RMS-protected files (tested with synthetic ZIP/OLE2 containers only).
- M2 items still unverified: FAT32 / exFAT / network shares, real Controlled Folder Access denial, real OneDrive online-only file, real sync client attributes, and compiling `platform/unix.rs`.

## Open decisions for the project owner
1. **Push the M3 completion.** `da87af5`, `c80556f` and this handoff commit are local only.
2. **Unused files in Fresh Document.** Only Corporate Clean removes files the document does not use. Should Fresh Document remove them too?
3. **Other named data streams on in-place overwrite.** `ReplaceFileW` keeps every named stream of the original. MetaForge lists them (`carried_streams`) and warns that it did not examine them, but does not remove them. Should Overwrite offer to remove streams other than the download marker?
4. **A save is refused when the crash journal cannot be written** (so no untracked temp file is ever created). Confirm this is the wanted trade-off.

## Exact Next Step
1. With the project owner's approval, push `main` and confirm CI is green on the new head. CI does not run the Office open-check; it needs desktop Office.
2. Start **M4 — PDF Corpus Spike & PDF Engine** (`docs/PLAN.md` §5.2 and §8; read `ADR-005` and `ADR-012` first).
