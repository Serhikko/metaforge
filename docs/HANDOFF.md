# Session Handoff

- **Last updated:** 2026-12-03
- **Current Milestone:** M3 — Native OOXML Engine (`.docx`, `.xlsx`, `.pptx`) + Real Office Gate — **engine, tests, CI PII check, and real Microsoft 365 open-check gate implemented and passing locally**; Open XML SDK validation and LibreOffice-authored fixtures remain open (see "Not verified").
- **Branch:** `main` (2 commits ahead of `origin/main` before this docs commit; **not pushed** — the project owner decides when to push).
  - `0f80875` `feat(m3): implement native OOXML engine, magic-byte router and M2 save integration`
  - `a7660d5` `test(m3): add sanitized Microsoft 365 fixtures, CI PII check, integration tests and Office gate`
  - Base commit on `origin/main`: `0c8149f` (`docs: M2 is complete with CI green`).

## State
- Toolchain: Rust `1.100.1` (`rust-toolchain.toml`), Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64` (SHA-256 verified in `src-tauri/resources/exiftool/`).
- Exact-pinned dependencies added in M3 (`src-tauri/Cargo.toml` + `src-tauri/Cargo.lock`):
  - `zip = { version = "=9.9.0", default-features = false, features = ["deflate"] }` (uses `zlib-rs` pure Rust deflate; no `time`, no encryption, no legacy codecs)
  - `quick-xml = { version = "=0.42.0", default-features = false }`
- Local checks, all passing on Windows 11 / NTFS:
  - `npm run lint` — PASS
  - `npm run build` (`tsc --noEmit` + `vite build`) — PASS
  - `scripts/check-fixture-pii.ps1` — PASS (4 archives, 98 text/XML entries scanned, 0 violations)
  - `cargo fmt --check` — PASS
  - `cargo clippy --all-targets --locked -- -D warnings` — PASS
  - `cargo test --locked` — **172 tests passed, 0 failed, 0 ignored**:
    - 125 unit tests in `metaforge_lib` (all 102 existing M1/M2 tests + 22 new OOXML unit tests + 1 new router unit test)
    - 28 existing M2 NTFS integration tests (`src-tauri/tests/m2_ntfs_safety.rs`)
    - 19 new M3 OOXML integration tests (`src-tauri/tests/m3_ooxml.rs`)
  - `cargo deny --locked check` — PASS (`advisories ok, bans ok, licenses ok, sources ok`)
  - Real Microsoft 365 automation open-check (`scripts/labs/check-ooxml-office.ps1` driving `src-tauri/examples/ooxml_office_gate.rs`) — **PASS 9/9 on Office build `16.0.20625`**:
    - Word (`OpenAndRepair := False`, read-only, alerts off): `word_noop.docx` (`comments=1`), `word_corporate_clean.docx` (`comments=0`, body text intact), `word_fresh_doc.docx` (`comments=1`), `word_date_only.docx` (`comments=1`), `word_tracked_anonymised.docx` (`comments=0`, `revisions=2`, all revision authors verified as `"Author"`).
    - Excel (read-only, alerts off): `excel_corporate_clean.xlsx` (`sheets=2`, `notes=0`, `A1='Metric'`, `B2='42'`), `excel_fresh_doc.xlsx` (`sheets=2`, `notes=1`, `A1='Metric'`, `B2='42'`).
    - PowerPoint (read-only, no window): `ppt_corporate_clean.pptx` (`slides=1`, `comments=0`, title and speaker note intact), `ppt_fresh_doc.pptx` (`slides=1`, `comments=1`, title and speaker note intact).

## What is done and tested in M3
- **Magic-byte + OPC router (`src-tauri/src/router.rs`) & OLE2 stream classifier (`src-tauri/src/engines/ooxml/ole2.rs`)**
  - Routes files without trusting filename extensions and without modifying `LastAccessTime` (`open_read_no_atime`).
  - Rejects ZIP + PDF polyglots (`PK\x03\x04` at offset 0 with `%PDF-` in the first 1024 bytes, `AppError::PolyglotFile`).
  - Pure-Rust read-only OLE2 CFBF directory parser distinguishes password-encrypted OOXML (`EncryptionInfo` + `EncryptedPackage`), RMS/IRM (`DRMContent`), and legacy `.doc`/`.xls`/`.ppt`.
  - Classifies OOXML main parts via `/_rels/.rels` + `[Content_Types].xml`: `.docx`/`.xlsx`/`.pptx` are `Supported`; `.docm`/`.xlsm`/`.pptm`, Strict OOXML, templates/slideshows, `.xlsb`, and digitally signed packages (`_xmlsignatures/` or signature origin rel) are `InspectOnly` and refused for writes.
- **Strict ZIP container pre-validator & order/CRC-preserving writer (`src-tauri/src/engines/ooxml/container.rs`)**
  - Pre-validates central directory, EOCD/ZIP64 EOCD, and every Local File Header before `zip::ZipArchive` reads an entry: rejects leading/trailing garbage, multi-disk archives, duplicate entry names (case-insensitive), `\`, `..`, `.`, leading `/`, `:`, NUL, non-UTF-8 names, encrypted entries, methods outside Stored/Deflate, mismatched Info-ZIP `0x7075` Unicode Path extra fields, local-vs-central mismatches, and overlapping data spans.
  - Enforces counting-reader actual-inflated byte caps (`MAX_ZIP_ENTRIES = 10_000`, `MAX_XML_PART_BYTES = 256 MiB`, `MAX_TOTAL_INFLATED_BYTES = 1 GiB`) with no compression-ratio cap (`O7`).
  - Rebuilds archives in original entry order using `ZipWriter::raw_copy_file` (no-op / untouched entries) and `ZipWriter::raw_copy_file_touch` (stripping extended-timestamp extra fields and normalising untouched entries to `1980-01-01 00:00:00` without recompressing payloads, `O2`).
- **XML security guard & W3CDTF handling (`xml_guard.rs`, `w3cdtf.rs`, `props.rs`)**
  - Accepts UTF-8 and UTF-16 LE/BE (decoded to UTF-8); rejects UTF-32, non-UTF-8/16 declared encodings, `<!DOCTYPE ...>`, and nesting depth > 256 (`T2`).
  - `OoxmlDate` handles date-only (`YYYY-MM-DD`) and minute-precision (`YYYY-MM-DDTHH:MMZ`, `YYYY-MM-DDTHH:MM±HH:MM`) W3CDTF forms alongside second/sub-second forms without inventing seconds or UTC when round-tripping untouched values, and truncates edited Word timestamps to the minute (`N2`).
  - Typed read-modify-write structs for `docProps/core.xml`, `docProps/app.xml`, `docProps/custom.xml` (with `MSIP_Label_*` sensitivity-label protection), `*.rels`, and `[Content_Types].xml`, matching strictly by `(namespace URI, local name)` and preserving unknown child elements verbatim. Missing `docProps/core.xml` / `docProps/app.xml` inspect cleanly and are created cleanly if an edit sets a field.
- **Streaming story filters, broad detectors, Coverage Matrix, 4-layer cleanups & presets (`story.rs`, `detect.rs`, `presets.rs`, `mod.rs`)**
  - Streaming `quick-xml` `NsReader` -> `Writer` transforms for Word story parts (`commentRangeStart`/`commentRangeEnd`/`commentReference` + comment-only wrapper runs, `w:rsid*`, tracked-change author anonymisation + stripping both `w:date` and Microsoft 365's `w16du:dateUtc`), `word/settings.xml` (`w:rsids`, `w14:docId`, `w15:docId`), `xl/workbook.xml` (`x15ac:absPath` and empty `mc:AlternateContent` wrapper), `xl/worksheets/sheet*.xml` (`<legacyDrawing r:id="..."/>`), and `xl/drawings/vmlDrawing*.vml` (removes entire VML part only when notes-only; strips only Note shapes when form controls coexist).
  - `customXml/item*.xml` root-namespace classifier removes SharePoint/document-management metadata while preserving bibliography/citations and cover-page properties (`O11`).
  - Broad detectors (`O5`) + per-format `OoxmlCoverageMatrix` (`O4`): author/company/custom props, comments/people/authors, `rsids`/`docIds`, tracked changes (blocks Clean by default unless explicit override), cached Word fields (`AUTHOR`, `FILENAME`, `USERNAME`, `USERINITIALS`, `SAVEDBY`), Excel `absPath`/hidden sheets/PivotTable caches/external links, PowerPoint speaker notes, thumbnails, `MSIP_Label_*`/`LabelInfo.xml`, external relationships, printer settings, embedded objects, embedded media, VBA macros, and non-1980 ZIP timestamps.
  - Explicit `Corporate Clean` and `Fresh Document` presets (`O14`).
  - Full M2 save-pipeline integration (`save_ooxml_edit` -> `FileRegistry::open_verified` -> `StagedFile::create_in` -> `rewrite_ooxml_stream` -> `verify_with(verify_ooxml_staged)` -> `commit_staged_file` -> `registry.refresh_after_save` on both in-place `Ok` and `Err` with `original_after`). `inspect_ooxml_path` calls `read_os_timestamps` before reading content.
  - Typed error codes added in `src-tauri/src/error.rs` (30 total codes; 6 added in M3: `malformed_package`, `archive_limit_exceeded`, `polyglot_file`, `unsupported_format`, `tracked_changes_present`, `invalid_property`).
- **Sanitized Microsoft 365 fixtures & CI PII hygiene check (`O13`)**
  - Checked in 4 sanitized Microsoft 365 (`16.0.20625`) fixtures under `src-tauri/tests/fixtures/ooxml/` (`word_sample.docx`, `word_tracked.docx`, `excel_sample.xlsx`, `ppt_sample.pptx`) with documented checklist in `src-tauri/tests/fixtures/README.md`.
  - Added `scripts/check-fixture-pii.ps1`, wired into `.github/workflows/ci.yml`, plus Rust test `checked_in_fixtures_contain_no_personal_data_leaks`.

## What is partial
- **M3 Exit Gate** is mostly complete, with two items still open (not ticked in `docs/PLAN.md`):
  1. **Open XML SDK validation** was not run locally because no `.NET SDK` is installed on this machine (`dotnet --list-sdks` was empty).
  2. **LibreOffice-authored OOXML fixtures** were not generated or tested because LibreOffice (`soffice`) is not installed on this machine.
- No OOXML Tauri IPC commands are exposed to the frontend yet; M3 is Rust library code, fixtures, tests, and the real Office open-check harness (UI wiring is planned for M6).
- M3 commits have not yet been pushed to GitHub, so GitHub Actions CI has not run on them yet.

## Not verified — do not claim these work
- **Open XML SDK schema validation** on MetaForge's cleaned/edited outputs (no `.NET SDK` installed locally).
- **Real LibreOffice-authored OOXML files** (`soffice` not installed locally; non-standard prefixes, date-only/minute W3CDTF, and non-1980 ZIP stamps were tested only via programmatic ZIP fixtures).
- **Real Excel 365 modern threaded comments** (`xl/threadedComments/threadedComment*.xml` + `xl/persons/person.xml` generated by live Excel) — relationship URIs are wired into `parts.rs` and `discover_graph`, but the checked-in `excel_sample.xlsx` exercises legacy Notes (`comments1.xml` + `vmlDrawing1.vml` + `<legacyDrawing>`), not modern threaded comments.
- **Office versions other than desktop Microsoft 365 build `16.0.20625`** (e.g., Office 2016/2019/2021, Office for macOS, Office on the Web, Google Docs import).
- **Real Office-authored Strict OOXML, macro-enabled (`.docm`/`.xlsm`/`.pptm`), digitally signed, password-encrypted, or RMS-protected files** (tested via synthetic programmatic ZIP/OLE2 containers, not live Office-generated files).
- **M2 items still unverified:** FAT32 / exFAT / network shares, real Controlled Folder Access denial, real OneDrive online-only file, real sync client attributes, and compiling `platform/unix.rs`.

## Open decisions for the project owner
1. **Other named data streams on in-place overwrite.** `ReplaceFileW` keeps every named stream of the original. MetaForge lists them (`carried_streams`) and warns that it did not examine them, but does not remove them. Should Overwrite offer to remove streams other than the download marker?
2. **A save is refused when the crash journal cannot be written** (so no untracked temp file is ever created). Confirm this is the wanted trade-off.

## Exact Next Step
1. Review M3 commits (`0f80875`, `a7660d5`, and this docs commit) and push to GitHub when the project owner approves to confirm `windows-latest` CI passes (`scripts/check-fixture-pii.ps1`, `cargo fmt`, `cargo clippy`, all 172 tests, `cargo deny`).
2. To close the two remaining M3 exit-gate items in the next work session:
   - Run Open XML SDK validation against the outputs of `src-tauri/examples/ooxml_office_gate.rs` (either locally after installing a `.NET SDK` or via a `windows-latest` CI step with `DocumentFormat.OpenXml`, which has `.NET SDK` preinstalled on GitHub runners).
   - Optionally generate and sanitize LibreOffice-authored `.docx`/`.xlsx`/`.pptx` fixtures (and a live Excel threaded-comment fixture) if LibreOffice is available, and re-run `scripts/check-fixture-pii.ps1`, `cargo test --locked`, and `scripts/labs/check-ooxml-office.ps1`.
3. Once the M3 exit gate is signed off by the project owner, begin **M4 — PDF Corpus Spike & PDF Engine** per `docs/PLAN.md` §5.2 and §8.
